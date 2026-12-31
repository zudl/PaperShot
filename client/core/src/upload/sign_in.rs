use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::account::Device;

pub const UNREADABLE: &str = "Could not read your sign-in. Connect again.";
pub const UNSAVED: &str = "Could not save your sign-in.";

/// By server, in a file only the user reads.
pub struct SignIns {
    file: PathBuf,
    /// Gets the file while it is still empty.
    created: fn(&Path),
}

type All = BTreeMap<String, Device>;

impl SignIns {
    /// `data`: the folder of the application.
    pub fn new(data: &Path, created: fn(&Path)) -> Self {
        let file = data.join("sign-in.json");
        Self { file, created }
    }

    fn read(&self) -> io::Result<All> {
        match fs::read(&self.file) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(All::new()),
            Err(error) => Err(error),
        }
    }

    pub fn load(&self, base: &str) -> io::Result<Option<Device>> {
        Ok(self.read()?.remove(base).filter(Device::valid))
    }

    pub fn store(&self, base: &str, device: &Device) -> io::Result<()> {
        // A damaged file must not keep the user from signing in.
        let mut all = self.read().unwrap_or_default();
        all.insert(base.into(), device.clone());
        self.write(&all)
    }

    pub fn delete(&self, base: &str) -> io::Result<()> {
        let mut all = self.read()?;
        if all.remove(base).is_none() {
            return Ok(());
        }
        self.write(&all)
    }

    fn write(&self, all: &All) -> io::Result<()> {
        let temp = self.file.with_extension("tmp");
        // One left by a crash would keep its rights.
        match fs::remove_file(&temp) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut new = OpenOptions::new();
        let mut file = new.write(true).create_new(true).mode(0o600).open(&temp)?;
        (self.created)(&temp);
        file.write_all(&serde_json::to_vec(all)?)?;
        file.sync_all()?;
        fs::rename(&temp, &self.file)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn only_the_user_reads_the_tokens_and_a_server_loses_only_its_own() {
        let name = format!("papershot-sign-in-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        fs::create_dir_all(&folder).unwrap();
        let all = SignIns::new(&folder, |_| {});
        let device = |token: &str| Device {
            token: token.into(),
            account_id: "a".into(),
            email: "a@example.test".into(),
        };
        let token = |base| all.load(base).unwrap().map(|device| device.token);
        let temp = folder.join("sign-in.tmp");
        fs::write(&temp, "").unwrap();
        fs::set_permissions(&temp, fs::Permissions::from_mode(0o644)).unwrap();
        for (base, given) in [("a", "1"), ("b", "2"), ("a", "3")] {
            all.store(base, &device(given)).unwrap();
            let mode = fs::metadata(&all.file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        all.delete("a").unwrap();
        assert_eq!((token("a"), token("b")), (None, Some("2".into())));

        fs::write(&all.file, "{").unwrap();
        assert!(all.load("b").is_err());
        all.store("b", &device("4")).unwrap();
        assert_eq!(token("b"), Some("4".into()));
        fs::remove_dir_all(&folder).unwrap();
    }
}
