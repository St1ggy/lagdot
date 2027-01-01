use std::collections::VecDeque;
use std::io;
use std::net::{IpAddr, ToSocketAddrs};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use url::{Host, Url};

pub const HISTORY_CHOICES: [usize; 4] = [5, 10, 15, 20];
pub const DEFAULT_HISTORY: usize = HISTORY_CHOICES[1];
pub const MAX_HISTORY: usize = HISTORY_CHOICES[3];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub interval: Duration,
    pub packet_size: u16,
    pub timeout: Duration,
    pub numeric: bool,
}

impl Settings {
    pub const MIN_INTERVAL_MS: u64 = 10;
    pub const MAX_INTERVAL_MS: u64 = 600_000;
    // Both Apple tools need room in the payload to record the send timestamp.
    pub const MIN_PACKET_SIZE: u16 = 16;
    pub const MAX_PACKET_SIZE: u16 = 65_507;
    pub const MIN_TIMEOUT_MS: u64 = 10;
    pub const MAX_TIMEOUT_MS: u64 = 60_000;
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(1),
            packet_size: 56,
            timeout: Duration::from_secs(1),
            numeric: true,
        }
    }
}

pub fn host_from_input(input: &str) -> Option<String> {
    let input = input.trim();
    if input.chars().any(char::is_whitespace) {
        return None;
    }
    if let Ok(ip) = input.parse::<IpAddr>() {
        return Some(ip.to_string());
    }
    let candidate = if input.contains("://") {
        input.to_owned()
    } else {
        format!("https://{input}")
    };
    let url = Url::parse(&candidate).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || input.starts_with(['-', '/', '\\'])
    {
        return None;
    }
    match url.host()? {
        Host::Domain(domain) => {
            let labels = domain.strip_suffix('.').unwrap_or(domain);
            (labels.len() <= 253
                && labels.split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                }))
            .then(|| domain.to_owned())
        }
        Host::Ipv4(ip) => Some(ip.to_string()),
        Host::Ipv6(ip) => Some(ip.to_string()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sample {
    Reply(f64),
    Timeout,
    NetworkError,
}

impl Sample {
    pub fn is_loss(self) -> bool {
        !matches!(self, Self::Reply(_))
    }
}

#[derive(Clone, Copy)]
pub struct Measurement {
    pub sample: Sample,
    pub at: Instant,
}

#[derive(Default)]
pub struct Cycle {
    pub checks: u64,
    pub peak: Option<f64>,
    measurements: VecDeque<Measurement>,
    lookback: Duration,
}

#[derive(Default, Debug, PartialEq)]
pub struct Summary {
    pub min: Option<f64>,
    pub avg: Option<f64>,
    pub max: Option<f64>,
    pub loss_percent: Option<f64>,
}

impl Cycle {
    pub fn with_lookback(lookback: Duration) -> Self {
        Self {
            lookback,
            ..Self::default()
        }
    }

    pub fn record(&mut self, sample: Sample, at: Instant) {
        self.checks += 1;
        if let Sample::Reply(ms) = sample {
            self.peak = Some(self.peak.map_or(ms, |peak| peak.max(ms)));
        }
        self.measurements.push_back(Measurement { sample, at });
        while self.measurements.len() > MAX_HISTORY
            && self
                .measurements
                .front()
                .is_some_and(|oldest| at.saturating_duration_since(oldest.at) >= self.lookback)
        {
            self.measurements.pop_front();
        }
    }

    pub fn measurements(&self) -> impl DoubleEndedIterator<Item = &Measurement> {
        self.measurements.iter()
    }

    pub fn recent(
        &self,
        count: usize,
    ) -> impl ExactSizeIterator<Item = &Measurement> + DoubleEndedIterator {
        self.measurements
            .iter()
            .skip(self.measurements.len().saturating_sub(count))
    }

    pub fn latest(&self) -> Option<Sample> {
        self.measurements
            .back()
            .map(|measurement| measurement.sample)
    }

    pub fn ratio(&self, ms: f64) -> f64 {
        match self.peak {
            Some(0.0) => 1.0,
            Some(peak) => (ms / peak).clamp(0.0, 1.0),
            None => 0.0,
        }
    }

    pub fn summary(&self, count: usize) -> Summary {
        let mut summary = Summary::default();
        let mut total = 0.0;
        let mut replies = 0;
        let recent = self.recent(count);
        let checks = recent.len();
        for measurement in recent {
            if let Sample::Reply(ms) = measurement.sample {
                total += ms;
                replies += 1;
                summary.min = Some(summary.min.map_or(ms, |min| min.min(ms)));
                summary.max = Some(summary.max.map_or(ms, |max| max.max(ms)));
            }
        }
        if replies != 0 {
            summary.avg = Some(total / f64::from(replies));
        }
        if checks != 0 {
            summary.loss_percent = Some(100.0 * (checks - replies as usize) as f64 / checks as f64);
        }
        summary
    }
}

#[derive(Debug)]
pub enum Event {
    Sample(Sample, Instant),
    Error(ProbeError),
}

#[derive(Debug)]
pub enum ProbeError {
    Lookup(String),
    Command(String),
}

pub struct Monitor {
    pub events: Receiver<Event>,
    pub interval: Duration,
    pub started_at: Instant,
    stop: Sender<()>,
    process: Arc<Process>,
}

#[derive(Default)]
struct Process {
    cancelled: AtomicBool,
    child: Mutex<Option<Child>>,
}

impl Monitor {
    pub fn start(host: String, settings: Settings) -> io::Result<Self> {
        let (events_tx, events) = mpsc::channel();
        let (stop, stop_rx) = mpsc::channel();
        let process = Arc::new(Process::default());
        let worker_process = Arc::clone(&process);
        let started_at = Instant::now();
        thread::Builder::new()
            .name("lagdot-probe".into())
            .spawn(move || {
                if let Err(error) = monitor(&host, settings, &stop_rx, &events_tx, &worker_process)
                {
                    let _ = events_tx.send(Event::Error(error));
                }
            })?;
        Ok(Self {
            events,
            interval: settings.interval,
            started_at,
            stop,
            process,
        })
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.process.cancelled.store(true, Ordering::Release);
        let _ = self.stop.send(());
        // Terminate a live child even during application exit. The worker reaps it.
        if let Some(child) = self.process.child.lock().unwrap().as_mut() {
            let _ = child.kill();
        }
    }
}

fn monitor(
    host: &str,
    settings: Settings,
    stop: &Receiver<()>,
    events: &Sender<Event>,
    process: &Process,
) -> Result<(), ProbeError> {
    let ip = match host.parse::<IpAddr>() {
        Ok(ip) => ip,
        Err(_) => (host, 0)
            .to_socket_addrs()
            .map_err(|error| ProbeError::Lookup(error.to_string()))?
            .next()
            .map(|address| address.ip())
            .ok_or_else(|| ProbeError::Lookup(host.to_owned()))?,
    };

    loop {
        let started = Instant::now();
        let Some(sample) = probe(ping_command(ip, settings), settings.timeout, stop, process)
            .map_err(|error| ProbeError::Command(error.to_string()))?
        else {
            return Ok(());
        };
        if events.send(Event::Sample(sample, Instant::now())).is_err()
            || cancelled(stop, settings.interval.saturating_sub(started.elapsed()))
        {
            return Ok(());
        }
    }
}

fn cancelled(stop: &Receiver<()>, wait: Duration) -> bool {
    !matches!(stop.recv_timeout(wait), Err(RecvTimeoutError::Timeout))
}

fn ping_command(ip: IpAddr, settings: Settings) -> Command {
    let mut command = Command::new(if ip.is_ipv4() {
        "/sbin/ping"
    } else {
        "/sbin/ping6"
    });
    command
        .env("LC_ALL", "C")
        .args(["-c", "1", "-s", &settings.packet_size.to_string()]);
    if ip.is_ipv4() {
        command.args(["-W", &settings.timeout.as_millis().to_string()]);
    }
    if settings.numeric {
        command.arg("-n");
    }
    command
        .arg(ip.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn probe(
    mut command: Command,
    timeout: Duration,
    stop: &Receiver<()>,
    process: &Process,
) -> io::Result<Option<Sample>> {
    {
        let mut slot = process.child.lock().unwrap();
        if process.cancelled.load(Ordering::Acquire) {
            return Ok(None);
        }
        *slot = Some(command.spawn()?);
    }

    let deadline = Instant::now() + timeout;
    let (stopped, timed_out) = loop {
        let exited = {
            let mut slot = process.child.lock().unwrap();
            match slot.as_mut().unwrap().try_wait() {
                Ok(status) => status.is_some(),
                Err(error) => {
                    let mut child = slot.take().unwrap();
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            }
        };
        if exited {
            break (false, false);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break (false, true);
        }
        if cancelled(stop, remaining.min(Duration::from_millis(12))) {
            break (true, false);
        }
    };
    let child = {
        let mut slot = process.child.lock().unwrap();
        if stopped || timed_out {
            let _ = slot.as_mut().unwrap().kill();
        }
        slot.take().unwrap()
    };
    let output = child.wait_with_output()?;
    if stopped || process.cancelled.load(Ordering::Acquire) {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    if let Some(ms) = reply_time(&stdout) {
        let timeout_ms = timeout.as_secs_f64() * 1000.0;
        return Ok(Some(if ms <= timeout_ms {
            Sample::Reply(ms)
        } else {
            Sample::Timeout
        }));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if reports_network_error(&stdout, &stderr) {
        return Ok(Some(Sample::NetworkError));
    }
    if timed_out || output.status.code() == Some(2) {
        return Ok(Some(Sample::Timeout));
    }
    let detail = stderr.lines().find(|line| !line.trim().is_empty());
    Err(io::Error::other(
        detail
            .map(str::to_owned)
            .unwrap_or_else(|| format!("ping: {}", output.status)),
    ))
}

fn reports_network_error(stdout: &str, stderr: &str) -> bool {
    stdout.lines().any(|line| {
        let line = line.to_ascii_lowercase();
        (line.contains("destination") && line.contains("unreachable"))
            || line.contains("time to live exceeded")
            || line.contains("time exceeded")
            || line.contains("packet too big")
    }) || stderr.lines().any(|line| {
        [
            "No route to host",
            "Host is down",
            "Network is unreachable",
            "Network is down",
        ]
        .iter()
        .any(|reason| line.ends_with(reason))
    })
}

fn reply_time(output: &str) -> Option<f64> {
    output
        .lines()
        .filter(|line| line.contains(" bytes from "))
        .find_map(|line| {
            let value = line
                .split_ascii_whitespace()
                .find_map(|part| part.strip_prefix("time="))?;
            let ms = value.parse::<f64>().ok()?;
            (ms.is_finite() && ms >= 0.0).then_some(ms)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_hosts_and_sites_but_not_options() {
        assert_eq!(
            host_from_input("https://пример.рф:443/path").as_deref(),
            Some("xn--e1afmkfd.xn--p1ai")
        );
        assert_eq!(
            host_from_input("example.com/path").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            host_from_input("https://[::1]:8080/").as_deref(),
            Some("::1")
        );
        assert_eq!(host_from_input("127.0.0.1").as_deref(), Some("127.0.0.1"));
        for input in [
            "",
            "-f",
            "example.com -f",
            "https://-f/",
            "https://u@host/",
            "file:///etc/hosts",
        ] {
            assert_eq!(host_from_input(input), None, "{input}");
        }
    }

    #[test]
    fn normalizes_addresses_and_checks_dns_label_limits() {
        let long_label = "x".repeat(63);
        let valid_domain = format!("{long_label}.{long_label}.{long_label}.{}", "y".repeat(61));
        for (input, expected) in [
            (" HTTP://EXAMPLE.COM:8080/a?query#fragment ", "example.com"),
            ("EXAMPLE.COM.", "example.com."),
            ("localhost", "localhost"),
            ("2001:0DB8:0:0::1", "2001:db8::1"),
            (&valid_domain, &valid_domain),
        ] {
            assert_eq!(host_from_input(input).as_deref(), Some(expected), "{input}");
        }
        for input in [
            "https://example.com:bad-port",
            "https://user:pass@example.com/",
            "ssh://example.com",
            "exa\nmple.com",
            "./example.com",
            "foo..example.com",
            "foo-.example.com",
            "foo_bar.example.com",
            "256.0.0.1",
            &format!("{long_label}z.com"),
            &format!("{valid_domain}z"),
        ] {
            assert_eq!(host_from_input(input), None, "{input}");
        }
    }

    #[test]
    fn peak_outlives_the_history_but_not_the_cycle() {
        let mut cycle = Cycle::default();
        let now = Instant::now();
        cycle.record(Sample::Reply(60.0), now);
        for _ in 0..9 {
            cycle.record(Sample::Reply(24.0), now);
        }
        cycle.record(Sample::Timeout, now);
        assert_eq!(cycle.checks, 11);
        assert_eq!(cycle.peak, Some(60.0));
        assert_eq!(cycle.ratio(24.0), 0.4);
        assert_eq!(
            cycle.summary(DEFAULT_HISTORY),
            Summary {
                min: Some(24.0),
                avg: Some(24.0),
                max: Some(24.0),
                loss_percent: Some(10.0),
            }
        );
        let cycle = Cycle::default();
        assert_eq!(cycle.checks, 0);
        assert_eq!(cycle.peak, None);
        assert_eq!(cycle.recent(DEFAULT_HISTORY).len(), 0);
    }

    #[test]
    fn network_errors_do_not_end_the_cycle_or_count_as_replies() {
        assert!(reports_network_error(
            "92 bytes from 192.0.2.1: Destination Host Unreachable",
            ""
        ));
        assert!(reports_network_error(
            "",
            "ping6: sendmsg: No route to host"
        ));
        assert!(!reports_network_error("Request timeout for icmp_seq 0", ""));
        assert!(!reports_network_error(
            "",
            "ping: socket: Operation not permitted"
        ));
        let mut cycle = Cycle::default();
        let now = Instant::now();
        cycle.record(Sample::Reply(24.0), now);
        cycle.record(Sample::NetworkError, now);
        assert_eq!(cycle.checks, 2);
        assert_eq!(cycle.peak, Some(24.0));
        assert_eq!(cycle.summary(DEFAULT_HISTORY).loss_percent, Some(50.0));
    }

    #[test]
    fn summary_uses_the_selected_window_and_excludes_losses_from_rtt() {
        let mut cycle = Cycle::default();
        let now = Instant::now();
        for ms in 1..=16 {
            cycle.record(Sample::Reply(f64::from(ms)), now);
        }
        for sample in [
            Sample::NetworkError,
            Sample::Reply(20.0),
            Sample::Timeout,
            Sample::Reply(30.0),
        ] {
            cycle.record(sample, now);
        }
        for (count, min, avg, loss) in [
            (5, 16.0, 22.0, 40.0),
            (10, 11.0, 16.375, 20.0),
            (15, 6.0, 171.0 / 13.0, 200.0 / 15.0),
            (20, 1.0, 186.0 / 18.0, 10.0),
        ] {
            assert_eq!(
                cycle.summary(count),
                Summary {
                    min: Some(min),
                    avg: Some(avg),
                    max: Some(30.0),
                    loss_percent: Some(loss),
                },
                "{count} checks"
            );
        }
        assert_eq!(cycle.latest(), Some(Sample::Reply(30.0)));
        assert_eq!(cycle.summary(0), Summary::default());
    }

    #[test]
    fn empty_and_all_loss_histories_have_different_loss_rates() {
        let mut cycle = Cycle::default();
        assert_eq!(cycle.summary(20), Summary::default());
        assert_eq!(cycle.latest(), None);
        cycle.record(Sample::Timeout, Instant::now());
        cycle.record(Sample::NetworkError, Instant::now());
        assert_eq!(
            cycle.summary(20),
            Summary {
                loss_percent: Some(100.0),
                ..Summary::default()
            }
        );
        assert_eq!(cycle.ratio(0.0), 0.0);
    }

    #[test]
    fn keeps_extra_samples_for_the_ecg_until_the_lookback_expires() {
        let mut cycle = Cycle::with_lookback(Duration::from_secs(30));
        let now = Instant::now();
        for seconds in 0..=24 {
            cycle.record(
                Sample::Reply(seconds as f64),
                now + Duration::from_secs(seconds),
            );
        }
        assert_eq!(cycle.measurements().count(), 25);
        let samples: Vec<_> = cycle.recent(5).map(|item| item.sample).collect();
        assert_eq!(samples, [20.0, 21.0, 22.0, 23.0, 24.0].map(Sample::Reply));

        cycle.record(Sample::Timeout, now + Duration::from_secs(30));
        assert_eq!(
            cycle.measurements().next().unwrap().at,
            now + Duration::from_secs(1)
        );
        cycle.record(Sample::NetworkError, now + Duration::from_secs(100));
        assert_eq!(cycle.measurements().count(), MAX_HISTORY);
        assert_eq!(cycle.checks, 27);
        assert_eq!(cycle.latest(), Some(Sample::NetworkError));
    }

    #[test]
    fn meter_ratio_handles_zero_and_clamps_to_the_run_peak() {
        let mut cycle = Cycle::default();
        let now = Instant::now();
        cycle.record(Sample::Reply(0.0), now);
        assert_eq!(cycle.ratio(0.0), 1.0);
        cycle.record(Sample::Reply(20.0), now);
        assert_eq!(cycle.ratio(0.0), 0.0);
        assert_eq!(cycle.ratio(7.5), 0.375);
        assert_eq!(cycle.ratio(40.0), 1.0);
    }

    #[test]
    fn extracts_the_echo_reply_not_the_summary() {
        assert_eq!(
            reply_time("64 bytes from 1.1.1.1: icmp_seq=0 ttl=53 time=40.968 ms"),
            Some(40.968)
        );
        assert_eq!(
            reply_time("16 bytes from ::1, icmp_seq=0 hlim=64 time=0.135 ms"),
            Some(0.135)
        );
        assert_eq!(
            reply_time(
                "Request timeout for icmp_seq 0\nround-trip min/avg/max/stddev = 0/0/0/0 ms"
            ),
            None
        );
    }

    #[test]
    fn ignores_invalid_rtt_values_and_keeps_searching_for_a_reply() {
        let output = "\
64 bytes from ::1: time=NaN ms
64 bytes from ::1: time=inf ms
64 bytes from ::1: time=-3 ms
64 bytes from ::1: time=? ms
64 bytes from ::1: icmp_seq=4 time=0 ms";
        assert_eq!(reply_time(output), Some(0.0));
        assert_eq!(reply_time("ping statistics: time=0.135 ms"), None);
    }

    #[test]
    fn builds_ipv4_and_ipv6_commands_with_the_requested_options() {
        let settings = Settings {
            packet_size: 128,
            timeout: Duration::from_millis(350),
            ..Settings::default()
        };
        let v4 = ping_command("127.0.0.1".parse().unwrap(), settings);
        assert_eq!(v4.get_program(), "/sbin/ping");
        assert!(
            v4.get_args()
                .eq(["-c", "1", "-s", "128", "-W", "350", "-n", "127.0.0.1"])
        );
        assert!(
            v4.get_envs()
                .any(|(key, value)| key == "LC_ALL" && value.is_some_and(|v| v == "C"))
        );
        let v6 = ping_command(
            "::1".parse().unwrap(),
            Settings {
                numeric: false,
                ..settings
            },
        );
        assert_eq!(v6.get_program(), "/sbin/ping6");
        assert!(v6.get_args().eq(["-c", "1", "-s", "128", "::1"]));
    }

    #[cfg(unix)]
    fn fake_ping(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", script])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    #[cfg(unix)]
    #[test]
    fn distinguishes_a_reply_timeout_and_network_failure() {
        for (script, sample) in [
            (
                "echo '64 bytes from ::1: icmp_seq=0 time=2.5 ms'",
                Sample::Reply(2.5),
            ),
            (
                "echo '64 bytes from ::1: icmp_seq=0 time=2000 ms'",
                Sample::Reply(2000.0),
            ),
            (
                "echo '64 bytes from ::1: icmp_seq=0 time=2001 ms'",
                Sample::Timeout,
            ),
            (
                "echo 'Request timeout for icmp_seq 0'; exit 2",
                Sample::Timeout,
            ),
            (
                "echo 'ping6: sendmsg: No route to host' >&2; exit 2",
                Sample::NetworkError,
            ),
            (
                "echo 'From ::1: Packet too big'; exit 2",
                Sample::NetworkError,
            ),
        ] {
            let (_stop, receiver) = mpsc::channel();
            let process = Process::default();
            let observed = probe(
                fake_ping(script),
                Duration::from_secs(2),
                &receiver,
                &process,
            );
            assert_eq!(observed.unwrap(), Some(sample), "{script}");
            assert!(process.child.lock().unwrap().is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn reports_the_actual_command_error_instead_of_a_timeout() {
        let (_stop, receiver) = mpsc::channel();
        let error = probe(
            fake_ping("printf '\\nping: socket: Operation not permitted\\n' >&2; exit 1"),
            Duration::from_secs(2),
            &receiver,
            &Process::default(),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "ping: socket: Operation not permitted");
    }

    #[cfg(unix)]
    #[test]
    fn deadline_and_stop_reap_a_running_probe() {
        let (stop, receiver) = mpsc::channel();
        let process = Process::default();
        let sleep = || fake_ping("exec /bin/sleep 5");
        assert_eq!(
            probe(sleep(), Duration::from_millis(10), &receiver, &process).unwrap(),
            Some(Sample::Timeout)
        );
        assert!(process.child.lock().unwrap().is_none());
        stop.send(()).unwrap();
        assert_eq!(
            probe(sleep(), Duration::from_secs(2), &receiver, &process).unwrap(),
            None
        );
        assert!(process.child.lock().unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn dropping_the_monitor_signals_stop_and_terminates_its_child() {
        let (stop, stopped) = mpsc::channel();
        let (_events_tx, events) = mpsc::channel();
        let process = Arc::new(Process::default());
        *process.child.lock().unwrap() = Some(fake_ping("exec /bin/sleep 5").spawn().unwrap());
        let monitor = Monitor {
            events,
            started_at: Instant::now(),
            interval: Duration::from_secs(1),
            stop,
            process: Arc::clone(&process),
        };
        drop(monitor);
        assert_eq!(stopped.try_recv(), Ok(()));
        assert!(process.cancelled.load(Ordering::Acquire));
        let mut child = process.child.lock().unwrap().take().unwrap();
        assert!(!child.wait().unwrap().success());
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires ICMP access on the macOS loopback interface"]
    fn monitor_reads_ipv4_and_ipv6_loopback_replies() {
        for host in ["127.0.0.1", "::1"] {
            let monitor = Monitor::start(host.into(), Settings::default()).unwrap();
            let event = monitor.events.recv_timeout(Duration::from_secs(3)).unwrap();
            match event {
                Event::Sample(Sample::Reply(ms), at) => {
                    assert!(ms.is_finite() && ms >= 0.0, "{host}: {ms} ms");
                    assert!(at >= monitor.started_at);
                }
                other => panic!("expected an echo reply from {host}, got {other:?}"),
            }
        }
    }
}
