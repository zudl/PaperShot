//! Proves to the application that an address is one of this server: a domain that lapsed can belong
//! to somebody else. The form is that of minisign, which the application can check.

use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::store::sync_dir;

pub struct Key {
    secret: SigningKey,
    id: [u8; 8],
}

impl Key {
    /// Made at the first start. The applications know it, so it is never replaced.
    pub fn open(data: &Path) -> Result<Self> {
        let path = data.join("server.key");
        let secret = match fs::read(&path) {
            Ok(bytes) => bytes.try_into().map_err(|_| {
                Error::Internal(
                    "The key of the server is damaged",
                    "server.key is damaged: put it back from a backup".into(),
                )
            })?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut secret = [0; 32];
                getrandom::fill(&mut secret).expect("random numbers of the system");
                let part = data.join("server.key.part");
                let mut options = File::options();
                let options = options.write(true).create(true).truncate(true).mode(0o600);
                let mut file = options.open(&part)?;
                file.write_all(&secret)?;
                file.sync_all()?;
                fs::rename(&part, &path)?;
                sync_dir(data)?;
                secret
            }
            Err(error) => return Err(error.into()),
        };
        let secret = SigningKey::from_bytes(&secret);
        let digest = Sha256::digest(secret.verifying_key().as_bytes());
        let id = digest[..8].try_into().expect("a longer digest");
        Ok(Self { secret, id })
    }

    pub fn public(&self) -> String {
        let public = self.secret.verifying_key();
        BASE64_STANDARD.encode([b"Ed", &self.id[..], public.as_bytes()].concat())
    }

    /// `None`: `asked` is not an address of this server. A stranger can pass the question on to it,
    /// so only the list tells whose address that is. `with_list`: the list goes with the answer.
    pub fn proof(
        &self,
        config: &Config,
        asked: &str,
        nonce: &str,
        with_list: bool,
    ) -> Option<String> {
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        let fits = (22..=64).contains(&nonce.len()) && nonce.chars().all(plain);
        if !fits || !config.addresses.iter().any(|address| address == asked) {
            return None;
        }
        let mut text = format!("papershot-server\n{nonce}\n{asked}");
        if with_list {
            text += &format!("\n{}", config.addresses.join("\n"));
        }
        let signature = self.secret.sign(text.as_bytes()).to_bytes();
        // The comment is empty, so its signature is of the signature alone.
        let comment = self.secret.sign(&signature).to_bytes();
        Some(format!(
            "untrusted comment: \n{}\ntrusted comment: \n{}\n",
            BASE64_STANDARD.encode([b"Ed", &self.id[..], &signature].concat()),
            BASE64_STANDARD.encode(comment)
        ))
    }
}
