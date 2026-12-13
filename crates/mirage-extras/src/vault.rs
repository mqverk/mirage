//! Encrypted credential/bookmark vault.
//!
//! Crypto: Argon2id (m = 64 MiB, t = 3, p = 4) derives a 256-bit key from the
//! passphrase and a random 16-byte salt. Every item is sealed independently
//! with ChaCha20-Poly1305 using a fresh random 12-byte nonce; the item id is
//! bound as associated data so ciphertexts cannot be swapped between records.
//!
//! File layout (all integers little-endian):
//!
//! ```text
//! magic       12 bytes  b"MIRAGEVAULT\0"
//! version     u16       currently 1
//! salt        16 bytes  random, generated once per vault
//! check_flag  u8        1 if a passphrase-check blob follows
//! check_nonce 12 bytes  (present when check_flag == 1)
//! check_len   u32
//! check_ct    bytes     AEAD(b"mirage-vault-check-v1")
//! count       u32
//! records     count * { id_len u16, id, kind u8, title_len u32, title,
//!                       updated_at u64, nonce 12, ct_len u32, ct }
//! ```
//!
//! The check blob lets `unlock` reject a wrong passphrase even when the vault
//! holds zero items.

use crate::error::{ExtrasError, ExtrasResult};
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use mirage_core::{Vault as VaultTrait, VaultError, VaultItem, VaultItemKind};
use rand::RngCore;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAGIC: &[u8; 12] = b"MIRAGEVAULT\0";
const VERSION: u16 = 1;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const CHECK_PLAINTEXT: &[u8] = b"mirage-vault-check-v1";
const CHECK_AAD: &[u8] = b"mirage-vault-check";
/// Upper bound for any length-prefixed field; rejects hostile files early.
const MAX_FIELD: usize = 16 * 1024 * 1024;

/// Argon2id parameters mandated by the product spec.
const ARGON_M_COST_KIB: u32 = 64 * 1024;
const ARGON_T_COST: u32 = 3;
const ARGON_P_COST: u32 = 4;

#[derive(Debug, Clone)]
struct Record {
    kind: VaultItemKind,
    title: String,
    updated_at_unix: u64,
    nonce: [u8; NONCE_LEN],
    ciphertext: Vec<u8>,
}

#[derive(Debug)]
struct VaultState {
    salt: [u8; SALT_LEN],
    key: Option<[u8; KEY_LEN]>,
    check: Option<([u8; NONCE_LEN], Vec<u8>)>,
    records: BTreeMap<String, Record>,
    dirty: bool,
}

/// File-backed encrypted vault. Cheap to share: all mutable state sits behind
/// a `Mutex`, which is what lets it implement the `&self`-based
/// [`mirage_core::Vault`] trait.
#[derive(Debug)]
pub struct ExtrasVault {
    path: PathBuf,
    state: Mutex<VaultState>,
}

impl ExtrasVault {
    /// Open (or initialise) a vault file. Does not unlock it.
    pub fn open(path: impl AsRef<Path>) -> ExtrasResult<Self> {
        let path = path.as_ref().to_path_buf();
        let state = if path.exists() {
            let bytes = fs::read(&path)?;
            parse_file(&bytes)?
        } else {
            let mut salt = [0u8; SALT_LEN];
            rand::thread_rng().fill_bytes(&mut salt);
            VaultState {
                salt,
                key: None,
                check: None,
                records: BTreeMap::new(),
                dirty: false,
            }
        };
        Ok(Self {
            path,
            state: Mutex::new(state),
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Derive the key and verify it against the check blob.
    pub fn unlock(&self, password: &str) -> ExtrasResult<()> {
        let mut state = self.lock_state()?;
        let key = derive_key(password, &state.salt)?;

        match &state.check {
            Some((nonce, ciphertext)) => {
                let mut buf = ciphertext.clone();
                let cipher = ChaCha20Poly1305::new(Key::from_slice(&key));
                cipher
                    .decrypt_in_place(Nonce::from_slice(nonce), CHECK_AAD, &mut buf)
                    .map_err(|_| ExtrasError::BadPassword)?;
                if buf != CHECK_PLAINTEXT {
                    return Err(ExtrasError::BadPassword);
                }
            }
            None => {
                // First unlock of a fresh vault: create the verifier.
                let (nonce, ciphertext) = seal(&key, CHECK_AAD, CHECK_PLAINTEXT)?;
                state.check = Some((nonce, ciphertext));
                state.dirty = true;
            }
        }

        state.key = Some(key);
        if state.dirty {
            save(&self.path, &mut state)?;
        }
        Ok(())
    }

    pub fn lock(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.key = None;
        }
    }

    #[must_use]
    pub fn is_unlocked(&self) -> bool {
        self.state.lock().map(|s| s.key.is_some()).unwrap_or(false)
    }

    pub fn put(&self, item: VaultItem) -> ExtrasResult<()> {
        let mut state = self.lock_state()?;
        let key = state.key.ok_or(ExtrasError::Locked)?;
        let (nonce, ciphertext) = seal(&key, item.id.as_bytes(), item.payload.as_bytes())?;
        state.records.insert(
            item.id,
            Record {
                kind: item.kind,
                title: item.title,
                updated_at_unix: item.updated_at_unix,
                nonce,
                ciphertext,
            },
        );
        state.dirty = true;
        save(&self.path, &mut state)
    }

    pub fn get(&self, id: &str) -> ExtrasResult<Option<VaultItem>> {
        let state = self.lock_state()?;
        let key = state.key.ok_or(ExtrasError::Locked)?;
        let Some(record) = state.records.get(id) else {
            return Ok(None);
        };
        Ok(Some(open_record(&key, id, record)?))
    }

    pub fn list(&self, kind: Option<VaultItemKind>) -> ExtrasResult<Vec<VaultItem>> {
        let state = self.lock_state()?;
        let key = state.key.ok_or(ExtrasError::Locked)?;
        let mut items = Vec::with_capacity(state.records.len());
        for (id, record) in &state.records {
            if kind.is_some_and(|k| k != record.kind) {
                continue;
            }
            items.push(open_record(&key, id, record)?);
        }
        Ok(items)
    }

    pub fn delete(&self, id: &str) -> ExtrasResult<()> {
        let mut state = self.lock_state()?;
        if state.key.is_none() {
            return Err(ExtrasError::Locked);
        }
        if state.records.remove(id).is_none() {
            return Ok(());
        }
        state.dirty = true;
        save(&self.path, &mut state)
    }

    fn lock_state(&self) -> ExtrasResult<std::sync::MutexGuard<'_, VaultState>> {
        self.state
            .lock()
            .map_err(|_| ExtrasError::Crypto("vault state poisoned".into()))
    }
}

impl VaultTrait for ExtrasVault {
    fn unlock(&self, password: &str) -> Result<(), VaultError> {
        ExtrasVault::unlock(self, password).map_err(to_core)
    }

    fn lock(&self) {
        ExtrasVault::lock(self);
    }

    fn is_unlocked(&self) -> bool {
        ExtrasVault::is_unlocked(self)
    }

    fn put(&self, item: VaultItem) -> Result<(), VaultError> {
        ExtrasVault::put(self, item).map_err(to_core)
    }

    fn get(&self, id: &str) -> Result<Option<VaultItem>, VaultError> {
        ExtrasVault::get(self, id).map_err(to_core)
    }

    fn list(&self, kind: Option<VaultItemKind>) -> Result<Vec<VaultItem>, VaultError> {
        ExtrasVault::list(self, kind).map_err(to_core)
    }

    fn delete(&self, id: &str) -> Result<(), VaultError> {
        ExtrasVault::delete(self, id).map_err(to_core)
    }
}

fn to_core(err: ExtrasError) -> VaultError {
    match err {
        ExtrasError::Locked => VaultError::Locked,
        ExtrasError::BadPassword => VaultError::BadPassword,
        ExtrasError::Io(e) => VaultError::Io(e),
        other => VaultError::Crypto(other.to_string()),
    }
}

fn derive_key(password: &str, salt: &[u8]) -> ExtrasResult<[u8; KEY_LEN]> {
    let params = Params::new(ARGON_M_COST_KIB, ARGON_T_COST, ARGON_P_COST, Some(KEY_LEN))
        .map_err(|e| ExtrasError::Crypto(format!("argon2 params: {e}")))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = [0u8; KEY_LEN];
    argon2
        .hash_password_into(password.as_bytes(), salt, &mut key)
        .map_err(|e| ExtrasError::Crypto(format!("argon2: {e}")))?;
    Ok(key)
}

fn seal(
    key: &[u8; KEY_LEN],
    aad: &[u8],
    plaintext: &[u8],
) -> ExtrasResult<([u8; NONCE_LEN], Vec<u8>)> {
    let mut nonce = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let mut buf = plaintext.to_vec();
    cipher
        .encrypt_in_place(Nonce::from_slice(&nonce), aad, &mut buf)
        .map_err(|e| ExtrasError::Crypto(format!("encrypt: {e}")))?;
    Ok((nonce, buf))
}

fn open_record(key: &[u8; KEY_LEN], id: &str, record: &Record) -> ExtrasResult<VaultItem> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let mut buf = record.ciphertext.clone();
    cipher
        .decrypt_in_place(Nonce::from_slice(&record.nonce), id.as_bytes(), &mut buf)
        .map_err(|_| ExtrasError::Crypto(format!("item {id} failed authentication")))?;
    let payload = String::from_utf8(buf)
        .map_err(|e| ExtrasError::Crypto(format!("item {id} is not utf-8: {e}")))?;
    Ok(VaultItem {
        id: id.to_string(),
        kind: record.kind,
        title: record.title.clone(),
        payload,
        updated_at_unix: record.updated_at_unix,
    })
}

fn save(path: &Path, state: &mut VaultState) -> ExtrasResult<()> {
    if !state.dirty {
        return Ok(());
    }
    let bytes = serialize(state)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp = path.with_extension("vault.tmp");
    {
        let mut file = fs::File::create(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    state.dirty = false;
    Ok(())
}

fn serialize(state: &VaultState) -> ExtrasResult<Vec<u8>> {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&state.salt);
    match &state.check {
        Some((nonce, ct)) => {
            out.push(1);
            out.extend_from_slice(nonce);
            out.extend_from_slice(&(ct.len() as u32).to_le_bytes());
            out.extend_from_slice(ct);
        }
        None => out.push(0),
    }
    out.extend_from_slice(&(state.records.len() as u32).to_le_bytes());
    for (id, record) in &state.records {
        let id_bytes = id.as_bytes();
        let title_bytes = record.title.as_bytes();
        if id_bytes.len() > u16::MAX as usize || title_bytes.len() > MAX_FIELD {
            return Err(ExtrasError::VaultFormat("field too large".into()));
        }
        out.extend_from_slice(&(id_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(id_bytes);
        out.push(kind_to_u8(record.kind));
        out.extend_from_slice(&(title_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(title_bytes);
        out.extend_from_slice(&record.updated_at_unix.to_le_bytes());
        out.extend_from_slice(&record.nonce);
        out.extend_from_slice(&(record.ciphertext.len() as u32).to_le_bytes());
        out.extend_from_slice(&record.ciphertext);
    }
    Ok(out)
}

fn parse_file(bytes: &[u8]) -> ExtrasResult<VaultState> {
    let mut r = Reader::new(bytes);
    let magic = r.take(MAGIC.len())?;
    if magic != MAGIC {
        return Err(ExtrasError::VaultFormat("bad magic".into()));
    }
    let version = r.u16()?;
    if version != VERSION {
        return Err(ExtrasError::VaultFormat(format!(
            "unsupported version {version}"
        )));
    }
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(r.take(SALT_LEN)?);

    let check = match r.u8()? {
        0 => None,
        1 => {
            let mut nonce = [0u8; NONCE_LEN];
            nonce.copy_from_slice(r.take(NONCE_LEN)?);
            let len = r.u32()? as usize;
            if len > MAX_FIELD {
                return Err(ExtrasError::VaultFormat("check blob too large".into()));
            }
            Some((nonce, r.take(len)?.to_vec()))
        }
        other => return Err(ExtrasError::VaultFormat(format!("bad check flag {other}"))),
    };

    let count = r.u32()? as usize;
    let mut records = BTreeMap::new();
    for _ in 0..count {
        let id_len = r.u16()? as usize;
        let id = String::from_utf8(r.take(id_len)?.to_vec())
            .map_err(|_| ExtrasError::VaultFormat("id is not utf-8".into()))?;
        let kind = kind_from_u8(r.u8()?)?;
        let title_len = r.u32()? as usize;
        if title_len > MAX_FIELD {
            return Err(ExtrasError::VaultFormat("title too large".into()));
        }
        let title = String::from_utf8(r.take(title_len)?.to_vec())
            .map_err(|_| ExtrasError::VaultFormat("title is not utf-8".into()))?;
        let updated_at_unix = r.u64()?;
        let mut nonce = [0u8; NONCE_LEN];
        nonce.copy_from_slice(r.take(NONCE_LEN)?);
        let ct_len = r.u32()? as usize;
        if ct_len > MAX_FIELD {
            return Err(ExtrasError::VaultFormat("ciphertext too large".into()));
        }
        let ciphertext = r.take(ct_len)?.to_vec();
        records.insert(
            id,
            Record {
                kind,
                title,
                updated_at_unix,
                nonce,
                ciphertext,
            },
        );
    }
    if r.remaining() != 0 {
        return Err(ExtrasError::VaultFormat("trailing bytes".into()));
    }
    Ok(VaultState {
        salt,
        key: None,
        check,
        records,
        dirty: false,
    })
}

fn kind_to_u8(kind: VaultItemKind) -> u8 {
    match kind {
        VaultItemKind::Bookmark => 0,
        VaultItemKind::Session => 1,
        VaultItemKind::VpnConfig => 2,
        VaultItemKind::Credential => 3,
        VaultItemKind::Note => 4,
    }
}

fn kind_from_u8(value: u8) -> ExtrasResult<VaultItemKind> {
    Ok(match value {
        0 => VaultItemKind::Bookmark,
        1 => VaultItemKind::Session,
        2 => VaultItemKind::VpnConfig,
        3 => VaultItemKind::Credential,
        4 => VaultItemKind::Note,
        other => return Err(ExtrasError::VaultFormat(format!("bad kind {other}"))),
    })
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, n: usize) -> ExtrasResult<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| ExtrasError::VaultFormat("length overflow".into()))?;
        if end > self.bytes.len() {
            return Err(ExtrasError::VaultFormat("truncated vault file".into()));
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> ExtrasResult<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> ExtrasResult<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> ExtrasResult<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> ExtrasResult<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempVault {
        path: PathBuf,
    }

    impl TempVault {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mirage-vault-test-{}-{n}.vault",
                std::process::id()
            ));
            let _ = fs::remove_file(&path);
            Self { path }
        }
    }

    impl Drop for TempVault {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
            let _ = fs::remove_file(self.path.with_extension("vault.tmp"));
        }
    }

    fn item(id: &str, kind: VaultItemKind, payload: &str) -> VaultItem {
        VaultItem {
            id: id.into(),
            kind,
            title: format!("title-{id}"),
            payload: payload.into(),
            updated_at_unix: 1_700_000_000,
        }
    }

    #[test]
    fn round_trip_persists_across_reopen() {
        let tmp = TempVault::new();
        {
            let vault = ExtrasVault::open(&tmp.path).unwrap();
            assert!(!vault.is_unlocked());
            vault.unlock("correct horse battery staple").unwrap();
            vault
                .put(item("b1", VaultItemKind::Bookmark, "https://example.com"))
                .unwrap();
            vault
                .put(item("c1", VaultItemKind::Credential, "user:pass"))
                .unwrap();
            assert_eq!(vault.list(None).unwrap().len(), 2);
        }
        let vault = ExtrasVault::open(&tmp.path).unwrap();
        vault.unlock("correct horse battery staple").unwrap();
        let got = vault.get("b1").unwrap().unwrap();
        assert_eq!(got.payload, "https://example.com");
        assert_eq!(got.kind, VaultItemKind::Bookmark);
        assert_eq!(
            vault.list(Some(VaultItemKind::Credential)).unwrap().len(),
            1
        );
        assert!(vault.get("missing").unwrap().is_none());
    }

    #[test]
    fn wrong_passphrase_is_typed_error() {
        let tmp = TempVault::new();
        let vault = ExtrasVault::open(&tmp.path).unwrap();
        vault.unlock("right").unwrap();
        vault
            .put(item("n1", VaultItemKind::Note, "secret"))
            .unwrap();
        vault.lock();
        assert!(!vault.is_unlocked());
        assert!(matches!(
            vault.unlock("wrong"),
            Err(ExtrasError::BadPassword)
        ));
        assert!(!vault.is_unlocked());
        assert!(matches!(vault.get("n1"), Err(ExtrasError::Locked)));
    }

    #[test]
    fn empty_vault_rejects_wrong_passphrase() {
        let tmp = TempVault::new();
        let vault = ExtrasVault::open(&tmp.path).unwrap();
        vault.unlock("alpha").unwrap();
        vault.lock();
        assert!(matches!(
            vault.unlock("beta"),
            Err(ExtrasError::BadPassword)
        ));
    }

    #[test]
    fn tampered_ciphertext_fails_authentication() {
        let tmp = TempVault::new();
        let vault = ExtrasVault::open(&tmp.path).unwrap();
        vault.unlock("pw").unwrap();
        vault
            .put(item("x", VaultItemKind::Note, "payload"))
            .unwrap();
        drop(vault);

        let mut bytes = fs::read(&tmp.path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        fs::write(&tmp.path, &bytes).unwrap();

        let vault = ExtrasVault::open(&tmp.path).unwrap();
        vault.unlock("pw").unwrap();
        assert!(vault.get("x").is_err(), "tampered item must not decrypt");
    }

    #[test]
    fn tampered_check_blob_rejects_unlock() {
        let tmp = TempVault::new();
        let vault = ExtrasVault::open(&tmp.path).unwrap();
        vault.unlock("pw").unwrap();
        drop(vault);

        let mut bytes = fs::read(&tmp.path).unwrap();
        // Header: 12 magic + 2 version + 16 salt + 1 flag + 12 nonce + 4 len.
        let check_ct_start = 12 + 2 + 16 + 1 + 12 + 4;
        bytes[check_ct_start] ^= 0x80;
        fs::write(&tmp.path, &bytes).unwrap();

        let vault = ExtrasVault::open(&tmp.path).unwrap();
        assert!(matches!(vault.unlock("pw"), Err(ExtrasError::BadPassword)));
    }

    #[test]
    fn file_has_versioned_header() {
        let tmp = TempVault::new();
        let vault = ExtrasVault::open(&tmp.path).unwrap();
        vault.unlock("pw").unwrap();
        let bytes = fs::read(&tmp.path).unwrap();
        assert_eq!(&bytes[..12], MAGIC);
        assert_eq!(u16::from_le_bytes([bytes[12], bytes[13]]), VERSION);
    }

    #[test]
    fn delete_removes_and_persists() {
        let tmp = TempVault::new();
        let vault = ExtrasVault::open(&tmp.path).unwrap();
        vault.unlock("pw").unwrap();
        vault.put(item("a", VaultItemKind::Note, "1")).unwrap();
        vault.put(item("b", VaultItemKind::Note, "2")).unwrap();
        vault.delete("a").unwrap();
        assert!(vault.get("a").unwrap().is_none());
        drop(vault);
        let vault = ExtrasVault::open(&tmp.path).unwrap();
        vault.unlock("pw").unwrap();
        assert_eq!(vault.list(None).unwrap().len(), 1);
    }

    #[test]
    fn trait_object_works() {
        let tmp = TempVault::new();
        let vault: Box<dyn VaultTrait> = Box::new(ExtrasVault::open(&tmp.path).unwrap());
        vault.unlock("pw").unwrap();
        vault.put(item("t", VaultItemKind::Bookmark, "u")).unwrap();
        assert_eq!(vault.get("t").unwrap().unwrap().payload, "u");
        vault.lock();
        assert!(!vault.is_unlocked());
    }
}
