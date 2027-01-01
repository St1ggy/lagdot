# LagDot

Live ping in the macOS menu bar. LagDot measures ICMP round-trip time to a domain or IP address and shows latency, timeouts, and packet loss.

<p>
  <img src="docs/images/minimal.png" width="294" alt="LagDot in light mode: Minimal view with the current latency and run maximum">
  <img src="docs/images/pulse.png" width="334" alt="LagDot in dark mode: Pulse view with a Wave chart and packet loss statistics">
</p>

## Build and run

Requires macOS 14+, Rust 1.85+, and the Xcode Command Line Tools.

```sh
sh scripts/bundle.sh
open target/LagDot.app
```

Click the menu bar indicator, enter a domain, URL, or IP, then press **Start**. For a URL, LagDot pings the host. **Minimal** shows the current latency and run peak; **Pulse** adds recent statistics and a Bars, ECG, or Wave chart.

Use the bookmark icon in the address field to save and switch between targets. Settings include the ping interval, packet size, timeout, chart history, and launch at login.

## Tests

```sh
cargo test --locked
python3 scripts/snapshot.py  # Offscreen UI checks and screenshots; requires Python 3
```

For a live check against your own Mac: `cargo test --locked monitor_reads_ipv4_and_ipv6_loopback_replies -- --ignored`.

## License

[MIT](LICENSE)
