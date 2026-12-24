//! CLI commands hold the directory lock exclusively during read-modify-write
//! cycles. Servers share it while loading their snapshot, then release it.
use crate::{
    account::{Account, validate_stored},
    error::{Error, Result, check},
};
use aws_lc_rs::aead::{self, Aad, Nonce, RandomizedNonceKey};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rustix::{fs::OFlags, process::geteuid};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
};
use zeroize::Zeroizing;

const STORE: &str = "accounts.enc";
const KEY: &str = "accounts.key";
const FORMAT: &[u8] = b"rust-mail-mcp:v1";
const MAX: u64 = 4 * 1024 * 1024;

pub struct Vault(RandomizedNonceKey);
impl Vault {
    fn with_key(bytes: &[u8]) -> Result<Self> {
        Ok(Self(
            RandomizedNonceKey::new(&aead::AES_256_GCM, bytes).map_err(|_| Error::Store)?,
        ))
    }
    pub fn ephemeral() -> Result<Self> {
        Self::with_key(Zeroizing::new(crate::random::bytes::<32>()?).as_slice())
    }
    // Per-account, process-local vaults keep search and sync state opaque.
    pub fn token(&self, value: &impl Serialize) -> Result<String> {
        Ok(URL_SAFE_NO_PAD.encode(self.seal(value)?))
    }
    pub fn decode<T: DeserializeOwned>(&self, token: &str) -> Result<T> {
        let invalid = || {
            Error::Invalid("Invalid or expired state token. Start a new search or change baseline")
        };
        if token.len() > 32768 {
            return Err(invalid());
        }
        let value = URL_SAFE_NO_PAD.decode(token).map_err(|_| invalid())?;
        self.open(&value).map_err(|_| invalid())
    }
    pub fn seal(&self, value: &impl Serialize) -> Result<Vec<u8>> {
        let mut bytes = Zeroizing::new(serde_json::to_vec(value).map_err(|_| Error::Store)?);
        let nonce = self
            .0
            .seal_in_place_append_tag(Aad::from(FORMAT), &mut *bytes)
            .map_err(|_| Error::Store)?;
        let output = [FORMAT, nonce.as_ref(), &bytes].concat();
        if output.len() as u64 > MAX {
            return Err(Error::Limit);
        }
        Ok(output)
    }
    pub fn open<T: DeserializeOwned>(&self, data: &[u8]) -> Result<T> {
        let (nonce, ciphertext) = data
            .strip_prefix(FORMAT)
            .and_then(|b| b.split_at_checked(12))
            .ok_or(Error::Store)?;
        let mut bytes = Zeroizing::new(ciphertext.to_vec());
        let plain = self
            .0
            .open_in_place(
                Nonce::try_assume_unique_for_key(nonce).map_err(|_| Error::Store)?,
                Aad::from(FORMAT),
                &mut bytes,
            )
            .map_err(|_| Error::Store)?;
        serde_json::from_slice(plain).map_err(|_| Error::Store)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Lock {
    Shared,
    Exclusive,
}

pub struct Store {
    dir: PathBuf,
    lock: File,
    mode: Lock,
    vault: Option<Vault>,
}
impl Store {
    pub fn for_user(mode: Lock) -> Result<Self> {
        // XDG paths must be absolute. Never pick up account secrets from
        // a relative working directory or a system-wide config search path.
        let root = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                std::env::home_dir()
                    .filter(|p| p.is_absolute())
                    .map(|p| p.join(".config"))
            })
            .ok_or(Error::Invalid(
                "Set an absolute XDG_CONFIG_HOME or HOME directory",
            ))?;
        Self::new(root.join("rust-mail-mcp"), mode)
    }

    pub fn new(dir: PathBuf, mode: Lock) -> Result<Self> {
        if !dir.try_exists()? {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)?;
        }
        let lock = OpenOptions::new()
            .read(true)
            .custom_flags((OFlags::NOFOLLOW | OFlags::DIRECTORY).bits().cast_signed())
            .open(&dir)?;
        let meta = lock.metadata()?;
        check(
            meta.uid() == geteuid().as_raw() && meta.mode() & 0o077 == 0,
            "Use a private account directory owned by this user with permissions 0700",
        )?;
        match mode {
            Lock::Shared => lock.try_lock_shared(),
            Lock::Exclusive => lock.try_lock(),
        }
        .map_err(|_| {
            Error::Invalid("Account files are locked by another process. Try again later")
        })?;
        let mut store = Self {
            dir,
            lock,
            mode,
            vault: None,
        };
        if store.exists(KEY)? {
            store.vault = Some(Vault::with_key(&store.read(KEY)?)?);
        }
        Ok(store)
    }
    fn exists(&self, name: &str) -> Result<bool> {
        match fs::symlink_metadata(self.dir.join(name)) {
            Ok(meta) if meta.is_file() => Ok(true),
            Ok(_) => Err(Error::File),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(_) => Err(Error::File),
        }
    }
    fn read(&self, name: &str) -> Result<Zeroizing<Vec<u8>>> {
        let f = OpenOptions::new()
            .read(true)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed())
            .open(self.dir.join(name))?;
        let meta = f.metadata()?;
        check(
            meta.is_file()
                && meta.nlink() == 1
                && meta.uid() == self.lock.metadata()?.uid()
                && meta.mode() & 0o077 == 0,
            "Expected private regular account files with permissions 0600",
        )?;
        let mut data = Zeroizing::new(Vec::new());
        f.take(MAX + 1).read_to_end(&mut data)?;
        if data.len() as u64 > MAX {
            return Err(Error::Limit);
        }
        Ok(data)
    }
    fn write(&self, name: &str, data: &[u8], replace: bool) -> Result<()> {
        let path = self.dir.join(name);
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir)?;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        tmp.write_all(data)?;
        tmp.as_file().sync_all()?;
        if replace {
            tmp.persist(path)
        } else {
            tmp.persist_noclobber(path)
        }
        .map_err(|_| Error::File)?;
        self.lock.sync_all()?;
        Ok(())
    }
    pub fn load(&self) -> Result<Vec<Account>> {
        if !self.exists(STORE)? {
            check(
                self.vault.is_none(),
                "Missing accounts.enc. Restore the matching backup before continuing",
            )?;
            return Ok(vec![]);
        }
        let accounts: Vec<Account> = self
            .vault
            .as_ref()
            .ok_or(Error::Store)?
            .open(&self.read(STORE)?)?;
        validate_stored(&accounts)?;
        Ok(accounts)
    }
    pub fn save(&mut self, accounts: &[Account]) -> Result<()> {
        check(
            self.mode == Lock::Exclusive,
            "Saving accounts requires an exclusive lock",
        )?;
        validate_stored(accounts)?;
        let replace = self.exists(STORE)?;
        if self.vault.is_none() {
            if replace {
                return Err(Error::Store);
            }
            let key = Zeroizing::new(crate::random::bytes::<32>()?);
            let vault = Vault::with_key(key.as_slice())?;
            let data = vault.seal(&accounts)?;
            self.write(KEY, key.as_slice(), false)?;
            self.vault = Some(vault);
            return self.write(STORE, &data, false);
        }
        let data = self.vault.as_ref().ok_or(Error::Store)?.seal(&accounts)?;
        self.write(STORE, &data, replace)
    }
}
