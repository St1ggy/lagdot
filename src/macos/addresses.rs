use crate::ping::host_from_input;

pub(super) struct SavedAddress {
    pub(super) input: String,
    pub(super) host: String,
}

#[derive(Default)]
pub(super) struct SavedAddresses(Vec<SavedAddress>);

impl SavedAddresses {
    pub(super) fn entries(&self) -> &[SavedAddress] {
        &self.0
    }

    pub(super) fn find(&self, host: &str) -> Option<usize> {
        self.0.iter().position(|saved| saved.host == host)
    }

    pub(super) fn add(&mut self, input: &str) {
        if let Some(host) = host_from_input(input) {
            if self.find(&host).is_none() {
                self.0.push(SavedAddress {
                    input: input.trim().to_owned(),
                    host,
                });
            }
        }
    }

    pub(super) fn toggle(&mut self, input: &str) -> bool {
        let Some(host) = host_from_input(input) else {
            return false;
        };
        if let Some(index) = self.find(&host) {
            self.0.remove(index);
        } else {
            self.0.push(SavedAddress {
                input: input.trim().to_owned(),
                host,
            });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_addresses_deduplicate_the_ping_target_and_keep_the_entered_address() {
        let mut saved = SavedAddresses::default();
        saved.add(" https://Example.COM/path ");
        saved.add("example.com");
        saved.add("::1");
        saved.add("-f");
        assert_eq!(saved.entries().len(), 2);
        assert_eq!(saved.entries()[0].input, "https://Example.COM/path");
        assert_eq!(saved.find("example.com"), Some(0));
        assert!(!saved.toggle("-f"));
        assert!(saved.toggle("example.com/another-path"));
        assert_eq!(saved.entries().len(), 1);
        assert_eq!(saved.entries()[0].host, "::1");
        assert!(saved.toggle("another.example"));
        assert_eq!(saved.find("another.example"), Some(1));
    }
}
