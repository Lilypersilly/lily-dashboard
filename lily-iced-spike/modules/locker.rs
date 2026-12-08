// @dash-id: locker
// @dash-title: Locker
// @dash-icon: 󰌾
// @dash-lifecycle: stateful
// @dash-hooks: init
// Dashpendencies: aead = { version = "0.5", features = ["stream"] }, aes-gcm = "0.10", argon2 = "0.5", hkdf = "0.12", sha2 = "0.10"

//! Encrypted local file locker tab (`Stateful`).
//!
//! Uses Argon2id + HKDF-SHA256 + streaming AES-256-GCM (1 MB chunks) packed into
//! `.lilar` block files up to 10 GB each. Temporary previews extract into RAM at
//! `/dev/shm/lily-locker` (`0700` dir / `0600` files) and are wiped on lock,
//! USB keyfile removal, or shutdown. Provides an in-RAM bridge for `Passwords`.

use aead::stream::{DecryptorBE32, EncryptorBE32};
use aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use hkdf::Hkdf;
use iced::alignment;
use iced::futures::{SinkExt, StreamExt};
use iced::widget::{
    column, container, mouse_area, operation as widget_op, progress_bar, row, stack, text,
    Id as WidgetId, Space,
};
use iced::{stream, Alignment, Element, Length, Subscription, Task};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::chrome::spawn_blocking_task;
use crate::core::events::{BusEvent, CoreEvent};
use crate::core::module::{
    register_vault_bridge, trigger_ram_wipe, zeroize_bytes, zeroize_string, DynTabModule,
    ModuleContext, ModuleKind, ModuleLifecycle, TabMeta, TabModule,
};
use crate::core::storage::write_atomic;
use crate::core::{bin_exists, lily_config_dir};
use crate::style::widgets::{
    destructive_btn, fav_item_btn, heading, line_del_btn, plan_fmt_btn, popover_card, primary_btn,
    search_bar, section_header, subnote, themed_input, themed_scrollable,
};
use crate::style::StyleTokens;

pub const LOCKER_PIN_INPUT_ID: &str = "locker-pin-input";
pub const LOCKER_SETUP_PIN_INPUT_ID: &str = "locker-setup-pin-input";
pub const LOCKER_SEARCH_INPUT_ID: &str = "locker-search-input";
pub const LOCKER_CAP_INPUT_ID: &str = "locker-cap-input";

const KEYFILE_NAME: &str = ".lily_master.key";
const INDEX_FILENAME: &str = "vault.lilar";
const RAM_EXTRACT_DIR: &str = "/dev/shm/lily-locker";
const LOCKER_PASSWORDS_FILENAME: &str = "passwords.txt";

const CHUNK_SIZE: usize = 1024 * 1024; // 1 MB plaintext chunks
const TAG_SIZE: usize = 16; // 16-byte AES-GCM authentication tag per chunk
const CIPHER_CHUNK_SIZE: usize = CHUNK_SIZE + TAG_SIZE;
const MAX_BLOCK_SIZE: u64 = 10 * 1024 * 1024 * 1024; // 10 GB ceiling per .lilar block

static ACTIVE_SESSION: OnceLock<Mutex<Option<UnlockedSession>>> = OnceLock::new();
static VAULT_REVISION: AtomicU64 = AtomicU64::new(1);

fn session_slot() -> &'static Mutex<Option<UnlockedSession>> {
    ACTIVE_SESSION.get_or_init(|| Mutex::new(None))
}

fn bump_vault_revision() {
    VAULT_REVISION.fetch_add(1, Ordering::Relaxed);
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
struct LockerAppConfig {
    #[serde(default)]
    vault_dir: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ChunkSegment {
    pub block_id: u32,
    pub offset: u64,
    pub cipher_len: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct VaultFileEntry {
    pub name: String,
    pub original_size: u64,
    pub file_salt: [u8; 16],
    pub stream_nonce: [u8; 7],
    pub segments: Vec<ChunkSegment>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct VaultIndex {
    pub next_block_id: u32,
    pub max_size_gb: u64,
    pub files: Vec<VaultFileEntry>,
    pub dead_bytes_per_block: HashMap<u32, u64>,
}

impl Default for VaultIndex {
    fn default() -> Self {
        Self {
            next_block_id: 1,
            max_size_gb: 50,
            files: Vec::new(),
            dead_bytes_per_block: HashMap::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Debug)]
pub struct VaultHeader {
    pub kek_salt: [u8; 16],
    pub dek_wrap_nonce: [u8; 12],
    pub wrapped_dek: Vec<u8>,
    pub requires_pin: bool,
    pub index_nonce: [u8; 12],
    pub encrypted_index: Vec<u8>,
}

struct UnlockedSession {
    vault_dir: PathBuf,
    dek: [u8; 32],
    kek_salt: [u8; 16],
    dek_wrap_nonce: [u8; 12],
    wrapped_dek: Vec<u8>,
    requires_pin: bool,
    index: VaultIndex,
}

impl Drop for UnlockedSession {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.dek);
    }
}

fn app_config_path() -> PathBuf {
    let dir = lily_config_dir();
    let _ = fs::create_dir_all(&dir);
    dir.join("locker.json")
}

fn load_app_config() -> LockerAppConfig {
    if let Ok(data) = fs::read_to_string(app_config_path()) {
        if let Ok(cfg) = serde_json::from_str::<LockerAppConfig>(&data) {
            return cfg;
        }
    }
    LockerAppConfig::default()
}

fn save_app_config(vault_dir: &str) {
    let cfg = LockerAppConfig {
        vault_dir: vault_dir.to_string(),
    };
    if let Ok(json) = serde_json::to_vec_pretty(&cfg) {
        write_atomic(&app_config_path(), &json, false);
    }
}

/// Generates cryptographically secure bytes modulated with Quantum entropy (XOR pool).
fn generate_quantum_bytes(len: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    if let Ok(mut f) = File::open("/dev/urandom") {
        let _ = f.read_exact(&mut bytes);
    }

    let url = "https://lizaonair.com/qrng/?min=100000000&max=999999999";
    if let Ok(output) = Command::new("curl")
        .args([
            "-sL",
            "-H",
            "Accept: application/json",
            "--max-time",
            "2",
            url,
        ])
        .output()
    {
        if output.status.success() {
            if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
                if let Some(num) = json.get("value").and_then(|v| v.as_u64()) {
                    let q_bytes = num.to_string().into_bytes();
                    if !q_bytes.is_empty() {
                        for (i, b) in bytes.iter_mut().enumerate() {
                            *b ^= q_bytes[i % q_bytes.len()];
                        }
                    }
                }
            }
        }
    }
    bytes
}

fn random_fixed<const N: usize>() -> [u8; N] {
    let mut arr = [0u8; N];
    if let Ok(mut f) = File::open("/dev/urandom") {
        let _ = f.read_exact(&mut arr);
    }
    arr
}

fn unescape_proc_mount_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let oct = &bytes[i + 1..i + 4];
            if oct.iter().all(|b| (b'0'..=b'7').contains(b)) {
                if let Ok(oct_str) = std::str::from_utf8(oct) {
                    if let Ok(val) = u8::from_str_radix(oct_str, 8) {
                        out.push(val as char);
                        i += 4;
                        continue;
                    }
                }
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn should_scan_mount_point(source: &str, mount_point: &str) -> bool {
    if mount_point.starts_with("/run/media/")
        || mount_point.starts_with("/media/")
        || mount_point.starts_with("/mnt/")
    {
        return true;
    }
    if !source.starts_with("/dev/") || source.starts_with("/dev/loop") {
        return false;
    }
    !matches!(
        mount_point,
        "/" | "/boot"
            | "/boot/efi"
            | "/home"
            | "/var"
            | "/usr"
            | "/opt"
            | "/tmp"
            | "/dev"
            | "/proc"
            | "/sys"
            | "/run"
            | "/etc"
            | "/root"
            | "/srv"
    )
}

/// Scans mounted filesystems (`/proc/mounts`) & standard Linux media directories for `.lily_master.key`.
pub fn find_usb_keyfile() -> Option<PathBuf> {
    if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
        for line in mounts.lines() {
            let mut parts = line.split_whitespace();
            let (Some(src), Some(mp)) = (parts.next(), parts.next()) else {
                continue;
            };
            let mp_unescaped = unescape_proc_mount_field(mp);
            if should_scan_mount_point(src, &mp_unescaped) {
                let candidate = PathBuf::from(&mp_unescaped).join(KEYFILE_NAME);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    let user = std::env::var("USER").unwrap_or_default();
    let mut bases = vec![PathBuf::from("/mnt")];
    if !user.is_empty() {
        bases.push(PathBuf::from(format!("/run/media/{}", user)));
        bases.push(PathBuf::from(format!("/media/{}", user)));
    }
    for base in bases {
        if let Ok(entries) = fs::read_dir(base) {
            for entry in entries.flatten() {
                let candidate = entry.path().join(KEYFILE_NAME);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Derives the 32-byte KEK from `(USB Keyfile Bytes || 4-digit PIN)` using Argon2id.
/// Must match GTK `modules/locker.rs` parameters (`64 MiB`, `t=3`, `p=1`, `len=32`).
pub fn derive_kek(usb_key_bytes: &[u8], pin: &str, salt: &[u8; 16]) -> Result<[u8; 32], String> {
    let mut combined = Vec::with_capacity(usb_key_bytes.len() + pin.len());
    combined.extend_from_slice(usb_key_bytes);
    combined.extend_from_slice(pin.as_bytes());

    let params = Params::new(64 * 1024, 3, 1, Some(32)).map_err(|e| e.to_string())?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);

    let mut kek = [0u8; 32];
    let res = argon2
        .hash_password_into(&combined, salt, &mut kek)
        .map_err(|e| format!("Argon2 error: {}", e));
    zeroize_bytes(&mut combined);
    res?;
    Ok(kek)
}

/// Derives a unique per-file 32-byte subkey from the Master DEK and the file's 16-byte salt.
pub fn derive_file_subkey(master_dek: &[u8; 32], file_salt: &[u8; 16]) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(Some(file_salt), master_dek);
    let mut subkey = [0u8; 32];
    hk.expand(b"lily-quantum-locker-file-key", &mut subkey)
        .expect("HKDF expand failed");
    subkey
}

fn block_path(vault_dir: &Path, block_id: u32) -> PathBuf {
    vault_dir.join(format!("block_{:03}.lilar", block_id))
}

fn safe_ram_extract_path(entry_name: &str) -> PathBuf {
    let leaf = Path::new(entry_name)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|n| !n.is_empty() && n != "." && n != "..")
        .unwrap_or_else(|| "file.bin".to_string());
    PathBuf::from(RAM_EXTRACT_DIR).join(leaf)
}

fn calculate_vault_physical_bytes(vault_dir: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(vault_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                if name.starts_with("block_") && name.ends_with(".lilar") {
                    if let Ok(meta) = p.metadata() {
                        total += meta.len();
                    }
                }
            }
        }
    }
    total
}

/// Rotates `vault.lilar` -> `.bak1` .. `.bak5` and atomically writes the updated index.
fn save_vault_index(session: &UnlockedSession) -> Result<(), String> {
    let mut index_json =
        serde_json::to_vec(&session.index).map_err(|e| format!("Serialize error: {}", e))?;

    let cipher = Aes256Gcm::new((&session.dek).into());
    let index_nonce = random_fixed::<12>();
    let enc_res = cipher
        .encrypt(Nonce::from_slice(&index_nonce), index_json.as_ref())
        .map_err(|_| "Failed to encrypt index".to_string());
    zeroize_bytes(&mut index_json);
    let encrypted_index = enc_res?;

    let header = VaultHeader {
        kek_salt: session.kek_salt,
        dek_wrap_nonce: session.dek_wrap_nonce,
        wrapped_dek: session.wrapped_dek.clone(),
        requires_pin: session.requires_pin,
        index_nonce,
        encrypted_index,
    };

    let serialized_header =
        serde_json::to_vec_pretty(&header).map_err(|e| format!("Header error: {}", e))?;

    let main_path = session.vault_dir.join(INDEX_FILENAME);
    let tmp_path = session.vault_dir.join("vault.lilar.tmp");

    fs::write(&tmp_path, &serialized_header).map_err(|e| format!("Write error: {}", e))?;

    if main_path.exists() {
        for i in (1..=4).rev() {
            let src = session.vault_dir.join(format!("vault.lilar.bak{}", i));
            let dst = session.vault_dir.join(format!("vault.lilar.bak{}", i + 1));
            if src.exists() {
                let _ = fs::rename(&src, &dst);
            }
        }
        let bak1 = session.vault_dir.join("vault.lilar.bak1");
        let _ = fs::copy(&main_path, &bak1);
    }

    fs::rename(&tmp_path, &main_path).map_err(|e| format!("Atomic rename failed: {}", e))?;
    Ok(())
}

/// Stream-encrypts a file from `src_path` in 1 MB chunks into `block_XXX.lilar`.
fn stream_encrypt_file_to_blocks<F>(
    vault_dir: &Path,
    master_dek: &[u8; 32],
    active_block_id: &mut u32,
    src_path: &Path,
    display_name: String,
    mut on_progress: F,
) -> Result<VaultFileEntry, String>
where
    F: FnMut(f64, String),
{
    let mut src_file = File::open(src_path).map_err(|e| format!("Open error: {}", e))?;
    let orig_size = src_file.metadata().map(|m| m.len()).unwrap_or(0);

    let file_salt = random_fixed::<16>();
    let stream_nonce = random_fixed::<7>();
    let mut subkey = derive_file_subkey(master_dek, &file_salt);

    let aead = Aes256Gcm::new((&subkey).into());
    zeroize_bytes(&mut subkey);
    let mut encryptor_opt = Some(EncryptorBE32::from_aead(aead, (&stream_nonce).into()));

    let mut segments: Vec<ChunkSegment> = Vec::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut bytes_processed = 0u64;

    if *active_block_id == 0 {
        *active_block_id = 1;
    }

    let result = (|| -> Result<VaultFileEntry, String> {
        loop {
            let mut read_len = 0;
            while read_len < CHUNK_SIZE {
                match src_file.read(&mut buf[read_len..]) {
                    Ok(0) => break,
                    Ok(n) => read_len += n,
                    Err(e) => return Err(format!("Read error: {}", e)),
                }
            }

            let is_eof = read_len < CHUNK_SIZE || {
                let pos = src_file.stream_position().unwrap_or(orig_size);
                pos >= orig_size
            };

            let chunk_slice = &buf[..read_len];
            let ciphertext = if is_eof {
                encryptor_opt
                    .take()
                    .ok_or_else(|| "Encryptor already consumed".to_string())?
                    .encrypt_last(Payload {
                        msg: chunk_slice,
                        aad: b"",
                    })
                    .map_err(|_| "Stream encrypt_last failed".to_string())?
            } else {
                encryptor_opt
                    .as_mut()
                    .ok_or_else(|| "Encryptor already consumed".to_string())?
                    .encrypt_next(Payload {
                        msg: chunk_slice,
                        aad: b"",
                    })
                    .map_err(|_| "Stream encrypt_next failed".to_string())?
            };

            let b_path = block_path(vault_dir, *active_block_id);
            let cur_block_len = b_path.metadata().map(|m| m.len()).unwrap_or(0);
            if cur_block_len > 0 && cur_block_len + (ciphertext.len() as u64) > MAX_BLOCK_SIZE {
                *active_block_id += 1;
            }

            let target_block_id = *active_block_id;
            let target_path = block_path(vault_dir, target_block_id);
            let mut block_file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&target_path)
                .map_err(|e| format!("Block open error: {}", e))?;

            let write_offset = block_file.metadata().map(|m| m.len()).unwrap_or(0);
            block_file
                .write_all(&ciphertext)
                .map_err(|e| format!("Block write error: {}", e))?;

            let c_len = ciphertext.len() as u64;
            if let Some(last_seg) = segments.last_mut() {
                if last_seg.block_id == target_block_id
                    && last_seg.offset + last_seg.cipher_len == write_offset
                {
                    last_seg.cipher_len += c_len;
                } else {
                    segments.push(ChunkSegment {
                        block_id: target_block_id,
                        offset: write_offset,
                        cipher_len: c_len,
                    });
                }
            } else {
                segments.push(ChunkSegment {
                    block_id: target_block_id,
                    offset: write_offset,
                    cipher_len: c_len,
                });
            }

            bytes_processed += read_len as u64;
            if orig_size > 0 {
                let pct = (bytes_processed as f64 / orig_size as f64).clamp(0.0, 1.0);
                on_progress(
                    pct,
                    format!("Encrypting {} ({:.0}%)...", display_name, pct * 100.0),
                );
            }

            if is_eof {
                break;
            }
        }

        Ok(VaultFileEntry {
            name: display_name,
            original_size: orig_size,
            file_salt,
            stream_nonce,
            segments,
        })
    })();

    zeroize_bytes(&mut buf);
    result
}

/// Stream-decrypts a `VaultFileEntry` from its `.lilar` blocks into `dest_path`.
fn stream_decrypt_file_from_blocks<F>(
    vault_dir: &Path,
    master_dek: &[u8; 32],
    entry: &VaultFileEntry,
    dest_path: &Path,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(f64, String),
{
    if let Some(parent) = dest_path.parent() {
        let _ = fs::create_dir_all(parent);
        if dest_path.starts_with(RAM_EXTRACT_DIR) {
            if let Ok(meta) = fs::metadata(parent) {
                let mut perms = meta.permissions();
                perms.set_mode(0o700);
                let _ = fs::set_permissions(parent, perms);
            }
        }
    }

    let mut out_file = File::create(dest_path).map_err(|e| format!("Create error: {}", e))?;
    if dest_path.starts_with(RAM_EXTRACT_DIR) {
        if let Ok(meta) = out_file.metadata() {
            let mut perms = meta.permissions();
            perms.set_mode(0o600);
            let _ = fs::set_permissions(dest_path, perms);
        }
    }

    let mut subkey = derive_file_subkey(master_dek, &entry.file_salt);
    let aead = Aes256Gcm::new((&subkey).into());
    zeroize_bytes(&mut subkey);
    let mut decryptor_opt = Some(DecryptorBE32::from_aead(aead, (&entry.stream_nonce).into()));

    let total_cipher: u64 = entry.segments.iter().map(|s| s.cipher_len).sum();
    let mut cipher_processed = 0u64;

    for (seg_idx, seg) in entry.segments.iter().enumerate() {
        let is_last_seg = seg_idx + 1 == entry.segments.len();
        let b_path = block_path(vault_dir, seg.block_id);
        let mut block_file =
            File::open(&b_path).map_err(|e| format!("Missing block {:03}: {}", seg.block_id, e))?;

        block_file
            .seek(SeekFrom::Start(seg.offset))
            .map_err(|e| format!("Seek error: {}", e))?;

        let mut remaining_in_seg = seg.cipher_len as usize;
        while remaining_in_seg > 0 {
            let to_read = remaining_in_seg.min(CIPHER_CHUNK_SIZE);
            let mut c_buf = vec![0u8; to_read];
            block_file
                .read_exact(&mut c_buf)
                .map_err(|e| format!("Block read error: {}", e))?;

            remaining_in_seg -= to_read;
            cipher_processed += to_read as u64;

            let is_eof = is_last_seg && remaining_in_seg == 0;
            let mut plaintext = if is_eof {
                decryptor_opt
                    .take()
                    .ok_or_else(|| "Decryptor already consumed".to_string())?
                    .decrypt_last(Payload {
                        msg: &c_buf,
                        aad: b"",
                    })
                    .map_err(|_| "Corrupted block or authentication tag mismatch!".to_string())?
            } else {
                decryptor_opt
                    .as_mut()
                    .ok_or_else(|| "Decryptor already consumed".to_string())?
                    .decrypt_next(Payload {
                        msg: &c_buf,
                        aad: b"",
                    })
                    .map_err(|_| "Corrupted chunk authentication tag!".to_string())?
            };

            let w_res = out_file
                .write_all(&plaintext)
                .map_err(|e| format!("Write error: {}", e));
            zeroize_bytes(&mut plaintext);
            w_res?;

            if total_cipher > 0 {
                let pct = (cipher_processed as f64 / total_cipher as f64).clamp(0.0, 1.0);
                on_progress(
                    pct,
                    format!("Decrypting {} ({:.0}%)...", entry.name, pct * 100.0),
                );
            }

            if is_eof {
                return Ok(());
            }
        }
    }

    Ok(())
}

/// Encrypts an in-memory byte slice directly into `.lilar` blocks (never touches disk/tmpfs in plaintext).
fn encrypt_bytes_to_blocks(
    vault_dir: &Path,
    master_dek: &[u8; 32],
    active_block_id: &mut u32,
    data: &[u8],
    display_name: String,
) -> Result<VaultFileEntry, String> {
    let orig_size = data.len() as u64;
    let file_salt = random_fixed::<16>();
    let stream_nonce = random_fixed::<7>();
    let mut subkey = derive_file_subkey(master_dek, &file_salt);

    let aead = Aes256Gcm::new((&subkey).into());
    zeroize_bytes(&mut subkey);
    let mut encryptor_opt = Some(EncryptorBE32::from_aead(aead, (&stream_nonce).into()));

    let mut segments: Vec<ChunkSegment> = Vec::new();
    if *active_block_id == 0 {
        *active_block_id = 1;
    }

    let mut offset = 0usize;
    loop {
        let end = (offset + CHUNK_SIZE).min(data.len());
        let chunk_slice = &data[offset..end];
        let is_eof = end >= data.len();

        let ciphertext = if is_eof {
            encryptor_opt
                .take()
                .ok_or_else(|| "Encryptor already consumed".to_string())?
                .encrypt_last(Payload {
                    msg: chunk_slice,
                    aad: b"",
                })
                .map_err(|_| "Stream encrypt_last failed".to_string())?
        } else {
            encryptor_opt
                .as_mut()
                .ok_or_else(|| "Encryptor already consumed".to_string())?
                .encrypt_next(Payload {
                    msg: chunk_slice,
                    aad: b"",
                })
                .map_err(|_| "Stream encrypt_next failed".to_string())?
        };

        let b_path = block_path(vault_dir, *active_block_id);
        let cur_block_len = b_path.metadata().map(|m| m.len()).unwrap_or(0);
        if cur_block_len > 0 && cur_block_len + (ciphertext.len() as u64) > MAX_BLOCK_SIZE {
            *active_block_id += 1;
        }

        let target_block_id = *active_block_id;
        let target_path = block_path(vault_dir, target_block_id);
        let mut block_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&target_path)
            .map_err(|e| format!("Block open error: {}", e))?;

        let write_offset = block_file.metadata().map(|m| m.len()).unwrap_or(0);
        block_file
            .write_all(&ciphertext)
            .map_err(|e| format!("Block write error: {}", e))?;

        let c_len = ciphertext.len() as u64;
        if let Some(last_seg) = segments.last_mut() {
            if last_seg.block_id == target_block_id
                && last_seg.offset + last_seg.cipher_len == write_offset
            {
                last_seg.cipher_len += c_len;
            } else {
                segments.push(ChunkSegment {
                    block_id: target_block_id,
                    offset: write_offset,
                    cipher_len: c_len,
                });
            }
        } else {
            segments.push(ChunkSegment {
                block_id: target_block_id,
                offset: write_offset,
                cipher_len: c_len,
            });
        }

        offset = end;
        if is_eof {
            break;
        }
    }

    Ok(VaultFileEntry {
        name: display_name,
        original_size: orig_size,
        file_salt,
        stream_nonce,
        segments,
    })
}

/// Decrypts a `VaultFileEntry` directly into an in-memory `Vec<u8>` (never writes plaintext to disk).
fn decrypt_entry_to_bytes(
    vault_dir: &Path,
    master_dek: &[u8; 32],
    entry: &VaultFileEntry,
) -> Result<Vec<u8>, String> {
    let mut subkey = derive_file_subkey(master_dek, &entry.file_salt);
    let aead = Aes256Gcm::new((&subkey).into());
    zeroize_bytes(&mut subkey);
    let mut decryptor_opt = Some(DecryptorBE32::from_aead(aead, (&entry.stream_nonce).into()));
    let mut out = Vec::with_capacity(entry.original_size as usize);

    for (seg_idx, seg) in entry.segments.iter().enumerate() {
        let is_last_seg = seg_idx + 1 == entry.segments.len();
        let b_path = block_path(vault_dir, seg.block_id);
        let mut block_file =
            File::open(&b_path).map_err(|e| format!("Missing block {:03}: {}", seg.block_id, e))?;
        block_file
            .seek(SeekFrom::Start(seg.offset))
            .map_err(|e| format!("Seek error: {}", e))?;

        let mut remaining_in_seg = seg.cipher_len as usize;
        while remaining_in_seg > 0 {
            let to_read = remaining_in_seg.min(CIPHER_CHUNK_SIZE);
            let mut c_buf = vec![0u8; to_read];
            block_file
                .read_exact(&mut c_buf)
                .map_err(|e| format!("Block read error: {}", e))?;

            remaining_in_seg -= to_read;
            let is_eof = is_last_seg && remaining_in_seg == 0;
            let mut plaintext = if is_eof {
                decryptor_opt
                    .take()
                    .ok_or_else(|| "Decryptor already consumed".to_string())?
                    .decrypt_last(Payload {
                        msg: &c_buf,
                        aad: b"",
                    })
                    .map_err(|_| "Corrupted block or authentication tag mismatch!".to_string())?
            } else {
                decryptor_opt
                    .as_mut()
                    .ok_or_else(|| "Decryptor already consumed".to_string())?
                    .decrypt_next(Payload {
                        msg: &c_buf,
                        aad: b"",
                    })
                    .map_err(|_| "Corrupted chunk authentication tag!".to_string())?
            };

            out.extend_from_slice(&plaintext);
            zeroize_bytes(&mut plaintext);
            if is_eof {
                return Ok(out);
            }
        }
    }

    Ok(out)
}

/// Loads `passwords.txt` from the unlocked Locker directly into RAM.
/// If no `passwords.txt` exists in the vault yet, creates an empty encrypted one automatically.
pub fn load_or_create_passwords_file() -> Result<String, String> {
    let existing = {
        let guard = session_slot()
            .lock()
            .map_err(|_| "Locker session mutex poisoned".to_string())?;
        let Some(s) = guard.as_ref() else {
            return Err("LOCKED".to_string());
        };
        s.index
            .files
            .iter()
            .find(|f| f.name == LOCKER_PASSWORDS_FILENAME)
            .cloned()
            .map(|entry| (s.vault_dir.clone(), s.dek, entry))
    };

    if let Some((vault_dir, mut dek, entry)) = existing {
        let bytes_res = decrypt_entry_to_bytes(&vault_dir, &dek, &entry);
        zeroize_bytes(&mut dek);
        let mut bytes = bytes_res?;
        let text = String::from_utf8_lossy(&bytes).to_string();
        zeroize_bytes(&mut bytes);
        return Ok(text);
    }

    save_passwords_file("")?;
    Ok(String::new())
}

/// Encrypts `content` directly from RAM into the unlocked Locker's `passwords.txt`.
pub fn save_passwords_file(content: &str) -> Result<(), String> {
    {
        let mut guard = session_slot()
            .lock()
            .map_err(|_| "Locker session mutex poisoned".to_string())?;
        let Some(s) = guard.as_mut() else {
            return Err("LOCKED".to_string());
        };

        let mut next_blk = s.index.next_block_id;
        let new_entry = encrypt_bytes_to_blocks(
            &s.vault_dir,
            &s.dek,
            &mut next_blk,
            content.as_bytes(),
            LOCKER_PASSWORDS_FILENAME.to_string(),
        )?;

        if let Some(last_seg) = new_entry.segments.last() {
            s.index.next_block_id = s.index.next_block_id.max(last_seg.block_id);
        }

        if let Some(pos) = s
            .index
            .files
            .iter()
            .position(|f| f.name == LOCKER_PASSWORDS_FILENAME)
        {
            let old = std::mem::replace(&mut s.index.files[pos], new_entry);
            for seg in old.segments {
                *s.index
                    .dead_bytes_per_block
                    .entry(seg.block_id)
                    .or_insert(0) += seg.cipher_len;
            }
        } else {
            s.index.files.push(new_entry);
        }

        save_vault_index(s)?;
    }

    bump_vault_revision();
    Ok(())
}

/// Surgical Atomic Vacuum:
/// Finds any block with dead space, streams all surviving segments into a brand-new block ID,
/// updates the index, and returns the compacted index + list of old block IDs to delete after saving.
fn run_atomic_vacuum<F>(
    vault_dir: &Path,
    mut index: VaultIndex,
    mut on_progress: F,
) -> Result<(VaultIndex, Vec<u32>), String>
where
    F: FnMut(f64, String),
{
    let fragmented_blocks: Vec<u32> = index
        .dead_bytes_per_block
        .iter()
        .filter(|&(_, &dead)| dead > 0)
        .map(|(&b_id, _)| b_id)
        .collect();

    if fragmented_blocks.is_empty() {
        return Ok((index, Vec::new()));
    }

    let mut old_blocks_to_remove = Vec::new();

    for (b_idx, old_block_id) in fragmented_blocks.iter().copied().enumerate() {
        let old_path = block_path(vault_dir, old_block_id);
        if !old_path.exists() {
            index.dead_bytes_per_block.remove(&old_block_id);
            continue;
        }

        index.next_block_id += 1;
        let new_block_id = index.next_block_id;
        let new_path = block_path(vault_dir, new_block_id);

        let mut old_file =
            File::open(&old_path).map_err(|e| format!("Vacuum open error: {}", e))?;
        let mut new_file: Option<File> = None;
        let mut new_offset = 0u64;
        let mut copy_buf = vec![0u8; 1024 * 1024];

        for file_entry in &mut index.files {
            for seg in &mut file_entry.segments {
                if seg.block_id == old_block_id {
                    let out_f = match new_file.as_mut() {
                        Some(f) => f,
                        None => {
                            let f = File::create(&new_path)
                                .map_err(|e| format!("Vacuum create error: {}", e))?;
                            new_file = Some(f);
                            new_file.as_mut().unwrap()
                        }
                    };

                    old_file
                        .seek(SeekFrom::Start(seg.offset))
                        .map_err(|e| e.to_string())?;

                    let mut rem = seg.cipher_len as usize;
                    let start_offset = new_offset;
                    while rem > 0 {
                        let step = rem.min(copy_buf.len());
                        old_file
                            .read_exact(&mut copy_buf[..step])
                            .map_err(|e| e.to_string())?;
                        out_f
                            .write_all(&copy_buf[..step])
                            .map_err(|e| e.to_string())?;
                        rem -= step;
                        new_offset += step as u64;
                    }

                    seg.block_id = new_block_id;
                    seg.offset = start_offset;
                }
            }
        }

        index.dead_bytes_per_block.remove(&old_block_id);
        old_blocks_to_remove.push(old_block_id);

        let pct = (b_idx + 1) as f64 / fragmented_blocks.len() as f64;
        on_progress(
            pct,
            format!(
                "Vacuumed block {:03} -> {:03}...",
                old_block_id, new_block_id
            ),
        );
    }

    Ok((index, old_blocks_to_remove))
}

pub fn format_bytes(bytes: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

fn lock_and_wipe_session_ram() {
    if let Ok(mut guard) = session_slot().lock() {
        *guard = None;
    }
    trigger_ram_wipe();
    let _ = fs::remove_dir_all(RAM_EXTRACT_DIR);
    bump_vault_revision();
}

fn create_vault_blocking(
    vault_dir_str: String,
    usb_dir_str: String,
    pin: String,
    max_gb: u64,
) -> Result<bool, String> {
    let v_str = vault_dir_str.trim().to_string();
    let u_str = usb_dir_str.trim().to_string();
    let pin_trimmed = pin.trim().to_string();

    if v_str.is_empty() {
        return Err("Select a Vault Storage Folder first!".to_string());
    }
    let v_path = PathBuf::from(&v_str);

    // If `vault.lilar` already exists in that folder, save config and switch to Lock screen.
    if v_path.join(INDEX_FILENAME).exists() {
        save_app_config(&v_str);
        return Ok(false);
    }

    if u_str.is_empty() {
        return Err("Select your USB stick folder to store .lily_master.key!".to_string());
    }
    if pin_trimmed.len() != 4 || !pin_trimmed.chars().all(|c| c.is_ascii_digit()) {
        return Err("PIN must be 4 digits (e.g. 1234)!".to_string());
    }

    let usb_key_path = PathBuf::from(&u_str).join(KEYFILE_NAME);
    let mut usb_key_bytes = if usb_key_path.is_file() {
        fs::read(&usb_key_path).unwrap_or_else(|_| generate_quantum_bytes(64))
    } else {
        let fresh = generate_quantum_bytes(64);
        if let Err(e) = fs::write(&usb_key_path, &fresh) {
            return Err(format!("Failed to write USB keyfile: {}", e));
        }
        fresh
    };

    let mut dek_vec = generate_quantum_bytes(32);
    let mut dek = [0u8; 32];
    dek.copy_from_slice(&dek_vec[..32]);
    zeroize_bytes(&mut dek_vec);

    let kek_salt = random_fixed::<16>();
    let kek_res = derive_kek(&usb_key_bytes, &pin_trimmed, &kek_salt);
    zeroize_bytes(&mut usb_key_bytes);
    let Ok(mut kek) = kek_res else {
        zeroize_bytes(&mut dek);
        return Err("Key derivation failed!".to_string());
    };

    let dek_wrap_nonce = random_fixed::<12>();
    let kek_cipher = Aes256Gcm::new((&kek).into());
    zeroize_bytes(&mut kek);
    let Ok(wrapped_dek) = kek_cipher.encrypt(Nonce::from_slice(&dek_wrap_nonce), dek.as_ref())
    else {
        zeroize_bytes(&mut dek);
        return Err("Failed to wrap DEK!".to_string());
    };

    let mut index = VaultIndex::default();
    index.max_size_gb = max_gb.max(1);

    let new_sess = UnlockedSession {
        vault_dir: v_path,
        dek,
        kek_salt,
        dek_wrap_nonce,
        wrapped_dek,
        requires_pin: true,
        index,
    };

    if let Err(e) = save_vault_index(&new_sess) {
        return Err(e);
    }

    save_app_config(&v_str);
    if let Ok(mut guard) = session_slot().lock() {
        *guard = Some(new_sess);
    }
    bump_vault_revision();
    Ok(true)
}

fn unlock_vault_with_key_blocking(
    vault_dir: &Path,
    usb_key_path: &Path,
    pin: &str,
) -> Result<(), String> {
    let mut usb_bytes = fs::read(usb_key_path).map_err(|_| "Cannot read USB Keyfile!".to_string())?;
    let index_path = vault_dir.join(INDEX_FILENAME);
    let raw_header = fs::read(&index_path).map_err(|_| "Cannot read vault.lilar!".to_string())?;
    let header = serde_json::from_slice::<VaultHeader>(&raw_header)
        .map_err(|_| "Corrupted vault.lilar header!".to_string())?;

    let kek_res = derive_kek(&usb_bytes, pin, &header.kek_salt);
    zeroize_bytes(&mut usb_bytes);
    let mut kek = kek_res.map_err(|_| "Argon2 error!".to_string())?;

    let kek_cipher = Aes256Gcm::new((&kek).into());
    zeroize_bytes(&mut kek);
    let mut dek_bytes = kek_cipher
        .decrypt(
            Nonce::from_slice(&header.dek_wrap_nonce),
            header.wrapped_dek.as_ref(),
        )
        .map_err(|_| "Wrong PIN or wrong USB key!".to_string())?;

    if dek_bytes.len() != 32 {
        zeroize_bytes(&mut dek_bytes);
        return Err("Invalid DEK length!".to_string());
    }

    let mut dek = [0u8; 32];
    dek.copy_from_slice(&dek_bytes);
    zeroize_bytes(&mut dek_bytes);

    let dek_cipher = Aes256Gcm::new((&dek).into());
    let index_res = dek_cipher
        .decrypt(
            Nonce::from_slice(&header.index_nonce),
            header.encrypted_index.as_ref(),
        )
        .map_err(|_| "Index authentication failed!".to_string());
    let mut index_json = match index_res {
        Ok(v) => v,
        Err(e) => {
            zeroize_bytes(&mut dek);
            return Err(e);
        }
    };

    let index_parse = serde_json::from_slice::<VaultIndex>(&index_json)
        .map_err(|_| "Failed to parse VaultIndex!".to_string());
    zeroize_bytes(&mut index_json);
    let index = match index_parse {
        Ok(idx) => idx,
        Err(e) => {
            zeroize_bytes(&mut dek);
            return Err(e);
        }
    };

    if let Ok(mut guard) = session_slot().lock() {
        *guard = Some(UnlockedSession {
            vault_dir: vault_dir.to_path_buf(),
            dek,
            kek_salt: header.kek_salt,
            dek_wrap_nonce: header.dek_wrap_nonce,
            wrapped_dek: header.wrapped_dek,
            requires_pin: header.requires_pin,
            index,
        });
    }
    zeroize_bytes(&mut dek);
    bump_vault_revision();
    Ok(())
}

fn unlock_vault_blocking(vault_dir_str: String, mut pin: String) -> Result<(), String> {
    let Some(usb_key_path) = find_usb_keyfile() else {
        zeroize_string(&mut pin);
        return Err("USB Keyfile missing!".to_string());
    };
    let res = unlock_vault_with_key_blocking(Path::new(&vault_dir_str), &usb_key_path, &pin);
    zeroize_string(&mut pin);
    res
}

fn open_picker(folder: bool, title: &str) -> Result<Option<String>, String> {
    if bin_exists("zenity") {
        let mut args = vec!["--file-selection", "--title", title];
        if folder {
            args.push("--directory");
        }
        let out = Command::new("zenity")
            .args(args)
            .output()
            .map_err(|e| format!("zenity error: {}", e))?;
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok((!p.is_empty()).then_some(p));
        }
        return Ok(None);
    }
    if bin_exists("kdialog") {
        let flag = if folder {
            "--getexistingdirectory"
        } else {
            "--getopenfilename"
        };
        let out = Command::new("kdialog")
            .args([flag, "--title", title])
            .output()
            .map_err(|e| format!("kdialog error: {}", e))?;
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok((!p.is_empty()).then_some(p));
        }
        return Ok(None);
    }
    Err("No zenity/kdialog picker installed.".to_string())
}

fn open_in_default_app(path: &Path) {
    let owned = path.to_path_buf();
    std::thread::spawn(move || {
        let _ = Command::new("xdg-open")
            .arg(&owned)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    });
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Screen {
    Setup,
    Locked,
    Unlocked,
}

#[derive(Clone, Debug)]
struct VaultFileRow {
    idx: usize,
    name: String,
    original_size: u64,
}

#[derive(Clone, Debug)]
struct VaultSnapshot {
    unlocked: bool,
    phys_bytes: u64,
    max_size_gb: u64,
    dead_bytes: u64,
    files: Vec<VaultFileRow>,
}

fn read_vault_snapshot() -> VaultSnapshot {
    let Ok(guard) = session_slot().lock() else {
        return VaultSnapshot {
            unlocked: false,
            phys_bytes: 0,
            max_size_gb: 50,
            dead_bytes: 0,
            files: Vec::new(),
        };
    };
    let Some(sess) = guard.as_ref() else {
        return VaultSnapshot {
            unlocked: false,
            phys_bytes: 0,
            max_size_gb: 50,
            dead_bytes: 0,
            files: Vec::new(),
        };
    };
    let phys_bytes = calculate_vault_physical_bytes(&sess.vault_dir);
    let dead_bytes = sess.index.dead_bytes_per_block.values().sum();
    let files = sess
        .index
        .files
        .iter()
        .enumerate()
        .map(|(idx, f)| VaultFileRow {
            idx,
            name: f.name.clone(),
            original_size: f.original_size,
        })
        .collect();
    VaultSnapshot {
        unlocked: true,
        phys_bytes,
        max_size_gb: sess.index.max_size_gb,
        dead_bytes,
        files,
    }
}

#[derive(Clone, Debug)]
pub enum PickerKind {
    SetupVaultFolder,
    SetupUsbFolder,
    AddFile,
    CopyDest(usize),
    ReplaceFile(usize),
}

#[derive(Clone, Debug)]
pub enum LockerMsg {
    UsbMountEvent,
    UsbProbeResult(Option<PathBuf>),

    OpenSetup,
    PickSetupVaultFolder,
    PickSetupUsbFolder,
    SetupMaxGbChanged(String),
    SetupPinChanged(String),
    CreateVault,
    VaultCreated(Result<bool, String>),

    UnlockPinChanged(String),
    UnlockFinished(Result<(), String>),

    LockNow,
    CapLabelPressed,
    CapEditChanged(String),
    SaveCapLimit,
    CancelCapEdit,
    SearchChanged(String),

    OpenVaultFile(usize),
    OpenFileMenu(usize),
    CloseFileMenu,
    AddFileClicked,
    CopyToHostClicked(usize),
    ReplaceFromRamClicked(usize),
    ReplaceWithFileClicked(usize),
    DeleteFromVaultClicked(usize),
    VacuumClicked,

    PickerFinished(PickerKind, Result<Option<String>, String>),

    WorkerProgress(f64, String),
    AddDone(Result<VaultFileEntry, String>),
    ReplaceDone(Result<(usize, VaultFileEntry), String>),
    ExtractDone(Result<(PathBuf, bool), String>),
    VacuumDone(Result<VaultIndex, String>),
}

pub struct LockerTab {
    screen: Screen,
    vault_dir: String,
    setup_usb_dir: String,
    setup_max_gb: String,
    setup_pin: String,
    setup_status: String,

    detected_keyfile: Option<PathBuf>,
    unlock_pin: String,
    lock_error: String,
    unlock_in_flight: bool,

    search_query: String,
    files: Vec<VaultFileRow>,
    phys_bytes: u64,
    max_size_gb: u64,
    dead_bytes: u64,
    status: String,

    editing_cap: bool,
    cap_edit_input: String,
    last_cap_click: Option<Instant>,
    file_menu_idx: Option<usize>,
    last_seen_revision: u64,
}

impl LockerTab {
    pub fn new() -> Self {
        let cfg = load_app_config();
        let snap = read_vault_snapshot();
        let detected_keyfile = find_usb_keyfile();
        let screen = if snap.unlocked {
            Screen::Unlocked
        } else if cfg.vault_dir.is_empty()
            || !Path::new(&cfg.vault_dir).join(INDEX_FILENAME).exists()
        {
            Screen::Setup
        } else {
            Screen::Locked
        };

        Self {
            screen,
            vault_dir: cfg.vault_dir,
            setup_usb_dir: String::new(),
            setup_max_gb: "50".to_string(),
            setup_pin: String::new(),
            setup_status: String::new(),
            detected_keyfile,
            unlock_pin: String::new(),
            lock_error: String::new(),
            unlock_in_flight: false,
            search_query: String::new(),
            files: snap.files,
            phys_bytes: snap.phys_bytes,
            max_size_gb: snap.max_size_gb,
            dead_bytes: snap.dead_bytes,
            status: "Ready.".to_string(),
            editing_cap: false,
            cap_edit_input: String::new(),
            last_cap_click: None,
            file_menu_idx: None,
            last_seen_revision: VAULT_REVISION.load(Ordering::Relaxed),
        }
    }

    fn sync_from_session(&mut self) {
        self.last_seen_revision = VAULT_REVISION.load(Ordering::Relaxed);
        let snap = read_vault_snapshot();
        if snap.unlocked {
            self.screen = Screen::Unlocked;
            self.phys_bytes = snap.phys_bytes;
            self.max_size_gb = snap.max_size_gb;
            self.dead_bytes = snap.dead_bytes;
            self.files = snap.files;
        } else {
            self.files.clear();
            self.phys_bytes = 0;
            self.dead_bytes = 0;
            self.file_menu_idx = None;
            self.editing_cap = false;
            if self.vault_dir.is_empty() || !Path::new(&self.vault_dir).join(INDEX_FILENAME).exists()
            {
                self.screen = Screen::Setup;
            } else {
                self.screen = Screen::Locked;
            }
        }
    }

    fn perform_lock(&mut self, ctx: &mut ModuleContext<'_>) {
        lock_and_wipe_session_ram();
        zeroize_string(&mut self.unlock_pin);
        self.lock_error.clear();
        self.unlock_in_flight = false;
        self.file_menu_idx = None;
        self.editing_cap = false;
        self.detected_keyfile = find_usb_keyfile();
        self.sync_from_session();
        ctx.events.publish(CoreEvent::LockerLocked);
    }

    fn refresh_usb_keyfile_task() -> Task<LockerMsg> {
        spawn_blocking_task(find_usb_keyfile).map(LockerMsg::UsbProbeResult)
    }

    fn start_encrypt_task(
        vault_dir: PathBuf,
        dek: [u8; 32],
        mut next_blk: u32,
        src_path: PathBuf,
        display_name: String,
        replace_idx: Option<usize>,
        remove_after: Option<PathBuf>,
    ) -> Task<LockerMsg> {
        Task::stream(stream::channel(
            32,
            move |mut output: iced::futures::channel::mpsc::Sender<LockerMsg>| async move {
                let (tx, mut rx) = iced::futures::channel::mpsc::unbounded::<LockerMsg>();
                std::thread::spawn(move || {
                    let mut dek_owned = dek;
                    let tx_prog = tx.clone();
                    let res = stream_encrypt_file_to_blocks(
                        &vault_dir,
                        &dek_owned,
                        &mut next_blk,
                        &src_path,
                        display_name,
                        move |pct, msg| {
                            let _ = tx_prog.unbounded_send(LockerMsg::WorkerProgress(pct, msg));
                        },
                    );
                    zeroize_bytes(&mut dek_owned);
                    if res.is_ok() {
                        if let Some(rm) = remove_after {
                            let _ = fs::remove_file(rm);
                        }
                    }
                    let done_msg = match replace_idx {
                        Some(idx) => LockerMsg::ReplaceDone(res.map(|e| (idx, e))),
                        None => LockerMsg::AddDone(res),
                    };
                    let _ = tx.unbounded_send(done_msg);
                });

                while let Some(msg) = rx.next().await {
                    if output.send(msg).await.is_err() {
                        break;
                    }
                }
            },
        ))
    }

    fn start_extract_task(
        vault_dir: PathBuf,
        dek: [u8; 32],
        entry: VaultFileEntry,
        dest_path: PathBuf,
        open_in_app: bool,
    ) -> Task<LockerMsg> {
        Task::stream(stream::channel(
            32,
            move |mut output: iced::futures::channel::mpsc::Sender<LockerMsg>| async move {
                let (tx, mut rx) = iced::futures::channel::mpsc::unbounded::<LockerMsg>();
                std::thread::spawn(move || {
                    let mut dek_owned = dek;
                    let tx_prog = tx.clone();
                    let res = stream_decrypt_file_from_blocks(
                        &vault_dir,
                        &dek_owned,
                        &entry,
                        &dest_path,
                        move |pct, msg| {
                            let _ = tx_prog.unbounded_send(LockerMsg::WorkerProgress(pct, msg));
                        },
                    )
                    .map(|_| (dest_path, open_in_app));
                    zeroize_bytes(&mut dek_owned);
                    let _ = tx.unbounded_send(LockerMsg::ExtractDone(res));
                });

                while let Some(msg) = rx.next().await {
                    if output.send(msg).await.is_err() {
                        break;
                    }
                }
            },
        ))
    }

    fn start_vacuum_task(vault_dir: PathBuf, index: VaultIndex) -> Task<LockerMsg> {
        Task::stream(stream::channel(
            32,
            move |mut output: iced::futures::channel::mpsc::Sender<LockerMsg>| async move {
                let (tx, mut rx) = iced::futures::channel::mpsc::unbounded::<LockerMsg>();
                std::thread::spawn(move || {
                    let tx_prog = tx.clone();
                    let res = run_atomic_vacuum(&vault_dir, index, move |pct, msg| {
                        let _ = tx_prog.unbounded_send(LockerMsg::WorkerProgress(pct, msg));
                    })
                    .map(|(new_idx, old_ids)| {
                        for old_id in old_ids {
                            let _ = fs::remove_file(block_path(&vault_dir, old_id));
                        }
                        new_idx
                    });
                    let _ = tx.unbounded_send(LockerMsg::VacuumDone(res));
                });

                while let Some(msg) = rx.next().await {
                    if output.send(msg).await.is_err() {
                        break;
                    }
                }
            },
        ))
    }
}

impl Default for LockerTab {
    fn default() -> Self {
        Self::new()
    }
}

impl TabModule for LockerTab {
    type Message = LockerMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "locker",
            title: "Locker",
            icon: "󰌾",
            lifecycle: ModuleLifecycle::Stateful,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: false,
        }
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        match self.screen {
            Screen::Locked if self.detected_keyfile.is_some() => Some(LOCKER_PIN_INPUT_ID),
            Screen::Setup => Some(LOCKER_SETUP_PIN_INPUT_ID),
            Screen::Unlocked => Some(LOCKER_SEARCH_INPUT_ID),
            _ => None,
        }
    }

    fn on_show(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        if VAULT_REVISION.load(Ordering::Relaxed) != self.last_seen_revision {
            self.sync_from_session();
        }
        Self::refresh_usb_keyfile_task()
    }

    fn on_hide(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.file_menu_idx = None;
        self.editing_cap = false;
        Task::none()
    }

    fn on_event(
        &mut self,
        event: &BusEvent,
        _ctx: &mut ModuleContext<'_>,
    ) -> Task<Self::Message> {
        match event {
            BusEvent::Core(CoreEvent::DrawerToggled(true)) => {
                if VAULT_REVISION.load(Ordering::Relaxed) != self.last_seen_revision {
                    self.sync_from_session();
                }
                Self::refresh_usb_keyfile_task()
            }
            BusEvent::Core(CoreEvent::DrawerToggled(false)) => {
                self.file_menu_idx = None;
                self.editing_cap = false;
                Task::none()
            }
            BusEvent::Custom { topic, .. } if topic == "popovers:close" => {
                self.file_menu_idx = None;
                Task::none()
            }
            BusEvent::Custom { topic, .. } if topic == "locker:changed" => {
                self.sync_from_session();
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        match msg {
            LockerMsg::UsbMountEvent => Self::refresh_usb_keyfile_task(),
            LockerMsg::UsbProbeResult(found) => {
                let had_key = self.detected_keyfile.is_some();
                let is_unlocked = session_slot()
                    .lock()
                    .map(|g| g.is_some())
                    .unwrap_or(false);
                self.detected_keyfile = found.clone();

                if is_unlocked && found.is_none() {
                    // USB Key was pulled out! Lock immediately and wipe RAM!
                    self.perform_lock(ctx);
                    return Task::none();
                }

                if !is_unlocked && self.screen == Screen::Locked && !had_key && found.is_some() {
                    return widget_op::focus(WidgetId::new(LOCKER_PIN_INPUT_ID));
                }
                Task::none()
            }

            LockerMsg::OpenSetup => {
                self.setup_status.clear();
                self.file_menu_idx = None;
                self.screen = Screen::Setup;
                Task::none()
            }
            LockerMsg::PickSetupVaultFolder => {
                ctx.play_sound("button_click");
                spawn_blocking_task(|| {
                    open_picker(true, "Select Vault Storage Folder")
                })
                .map(|res| LockerMsg::PickerFinished(PickerKind::SetupVaultFolder, res))
            }
            LockerMsg::PickSetupUsbFolder => {
                ctx.play_sound("button_click");
                spawn_blocking_task(|| open_picker(true, "Select Mounted USB Stick"))
                    .map(|res| LockerMsg::PickerFinished(PickerKind::SetupUsbFolder, res))
            }
            LockerMsg::SetupMaxGbChanged(v) => {
                self.setup_max_gb = v;
                Task::none()
            }
            LockerMsg::SetupPinChanged(v) => {
                self.setup_pin = v.chars().take(4).collect();
                Task::none()
            }
            LockerMsg::CreateVault => {
                ctx.play_sound("button_click");
                let v_dir = self.vault_dir.clone();
                let u_dir = self.setup_usb_dir.clone();
                let pin = std::mem::take(&mut self.setup_pin);
                let max_gb = self.setup_max_gb.trim().parse::<u64>().unwrap_or(50).max(1);
                self.setup_status = "Creating Quantum Vault...".to_string();
                spawn_blocking_task(move || create_vault_blocking(v_dir, u_dir, pin, max_gb))
                    .map(LockerMsg::VaultCreated)
            }
            LockerMsg::VaultCreated(Ok(entered_vault)) => {
                zeroize_string(&mut self.setup_pin);
                self.setup_status.clear();
                self.detected_keyfile = find_usb_keyfile();
                if entered_vault {
                    self.sync_from_session();
                    self.screen = Screen::Unlocked;
                } else {
                    self.screen = Screen::Locked;
                    if self.detected_keyfile.is_some() {
                        return widget_op::focus(WidgetId::new(LOCKER_PIN_INPUT_ID));
                    }
                }
                Task::none()
            }
            LockerMsg::VaultCreated(Err(err)) => {
                self.setup_status = err;
                Task::none()
            }

            LockerMsg::UnlockPinChanged(v) => {
                if self.unlock_in_flight {
                    return Task::none();
                }
                let next: String = v.chars().take(4).collect();
                self.unlock_pin = next;
                if self.unlock_pin.chars().count() < 4 {
                    return Task::none();
                }

                let pin = std::mem::take(&mut self.unlock_pin);
                let vault_dir = self.vault_dir.clone();
                self.unlock_in_flight = true;
                self.lock_error = "Unlocking...".to_string();
                spawn_blocking_task(move || unlock_vault_blocking(vault_dir, pin))
                    .map(LockerMsg::UnlockFinished)
            }
            LockerMsg::UnlockFinished(Ok(())) => {
                self.unlock_in_flight = false;
                zeroize_string(&mut self.unlock_pin);
                self.lock_error.clear();
                self.status = "Ready.".to_string();
                self.sync_from_session();
                ctx.play_sound("button_click");
                Task::none()
            }
            LockerMsg::UnlockFinished(Err(err)) => {
                self.unlock_in_flight = false;
                zeroize_string(&mut self.unlock_pin);
                self.lock_error = err;
                self.detected_keyfile = find_usb_keyfile();
                if self.detected_keyfile.is_some() {
                    widget_op::focus(WidgetId::new(LOCKER_PIN_INPUT_ID))
                } else {
                    Task::none()
                }
            }

            LockerMsg::LockNow => {
                ctx.play_sound("button_click");
                self.perform_lock(ctx);
                Task::none()
            }
            LockerMsg::CapLabelPressed => {
                let now = Instant::now();
                let is_double = self
                    .last_cap_click
                    .is_some_and(|prev| now.duration_since(prev) <= Duration::from_millis(400));
                self.last_cap_click = Some(now);
                if is_double {
                    self.cap_edit_input = self.max_size_gb.to_string();
                    self.editing_cap = true;
                    return widget_op::focus(WidgetId::new(LOCKER_CAP_INPUT_ID));
                }
                Task::none()
            }
            LockerMsg::CapEditChanged(v) => {
                self.cap_edit_input = v;
                Task::none()
            }
            LockerMsg::SaveCapLimit => {
                if let Ok(new_gb) = self.cap_edit_input.trim().parse::<u64>() {
                    let clamped = new_gb.max(1);
                    if let Ok(mut guard) = session_slot().lock() {
                        if let Some(s) = guard.as_mut() {
                            s.index.max_size_gb = clamped;
                            let _ = save_vault_index(s);
                        }
                    }
                    bump_vault_revision();
                    self.sync_from_session();
                }
                self.editing_cap = false;
                Task::none()
            }
            LockerMsg::CancelCapEdit => {
                self.editing_cap = false;
                Task::none()
            }
            LockerMsg::SearchChanged(q) => {
                self.search_query = q;
                Task::none()
            }

            LockerMsg::OpenVaultFile(idx) => {
                self.file_menu_idx = None;
                let info = session_slot().lock().ok().and_then(|g| {
                    let s = g.as_ref()?;
                    let entry = s.index.files.get(idx)?.clone();
                    Some((s.vault_dir.clone(), s.dek, entry))
                });
                let Some((v_dir, dek, entry)) = info else {
                    return Task::none();
                };
                let ram_path = safe_ram_extract_path(&entry.name);
                self.status = format!("Decrypting {}...", entry.name);
                Self::start_extract_task(v_dir, dek, entry, ram_path, true)
            }
            LockerMsg::OpenFileMenu(idx) => {
                self.file_menu_idx = Some(idx);
                ctx.play_sound("button_click");
                Task::none()
            }
            LockerMsg::CloseFileMenu => {
                self.file_menu_idx = None;
                Task::none()
            }
            LockerMsg::AddFileClicked => {
                self.file_menu_idx = None;
                let capacity_ok = session_slot()
                    .lock()
                    .ok()
                    .and_then(|g| {
                        let s = g.as_ref()?;
                        let phys = calculate_vault_physical_bytes(&s.vault_dir);
                        let max_b = s.index.max_size_gb.saturating_mul(1024 * 1024 * 1024);
                        Some(phys < max_b)
                    })
                    .unwrap_or(false);
                if !capacity_ok {
                    self.status = "Locker full, increase size or delete files!".to_string();
                    return Task::none();
                }
                ctx.play_sound("button_click");
                spawn_blocking_task(|| open_picker(false, "Select File to Encrypt into Vault"))
                    .map(|res| LockerMsg::PickerFinished(PickerKind::AddFile, res))
            }
            LockerMsg::CopyToHostClicked(idx) => {
                self.file_menu_idx = None;
                ctx.play_sound("button_click");
                spawn_blocking_task(|| open_picker(true, "Select Destination Folder for Copy"))
                    .map(move |res| LockerMsg::PickerFinished(PickerKind::CopyDest(idx), res))
            }
            LockerMsg::ReplaceFromRamClicked(idx) => {
                self.file_menu_idx = None;
                let info = session_slot().lock().ok().and_then(|g| {
                    let s = g.as_ref()?;
                    let entry = s.index.files.get(idx)?.clone();
                    let phys = calculate_vault_physical_bytes(&s.vault_dir);
                    let max_b = s.index.max_size_gb.saturating_mul(1024 * 1024 * 1024);
                    Some((
                        s.vault_dir.clone(),
                        s.dek,
                        s.index.next_block_id,
                        entry.name,
                        phys,
                        max_b,
                    ))
                });
                let Some((v_dir, dek, next_blk, name, phys_b, max_b)) = info else {
                    return Task::none();
                };
                let ram_file = safe_ram_extract_path(&name);
                if !ram_file.is_file() {
                    self.status =
                        "No edited file found in /dev/shm! Left-click to open first.".to_string();
                    return Task::none();
                }
                let new_len = ram_file.metadata().map(|m| m.len()).unwrap_or(0);
                if phys_b + new_len > max_b {
                    self.status =
                        "Locker full! Increase max size, delete files, or Vacuum.".to_string();
                    return Task::none();
                }
                self.status = format!("Replacing {} from RAM...", name);
                Self::start_encrypt_task(
                    v_dir,
                    dek,
                    next_blk,
                    ram_file.clone(),
                    name,
                    Some(idx),
                    Some(ram_file),
                )
            }
            LockerMsg::ReplaceWithFileClicked(idx) => {
                self.file_menu_idx = None;
                ctx.play_sound("button_click");
                spawn_blocking_task(|| open_picker(false, "Select Replacement File"))
                    .map(move |res| LockerMsg::PickerFinished(PickerKind::ReplaceFile(idx), res))
            }
            LockerMsg::DeleteFromVaultClicked(idx) => {
                self.file_menu_idx = None;
                let mut removed_name = None;
                if let Ok(mut guard) = session_slot().lock() {
                    if let Some(s) = guard.as_mut() {
                        if idx < s.index.files.len() {
                            let removed = s.index.files.remove(idx);
                            for seg in removed.segments {
                                *s.index
                                    .dead_bytes_per_block
                                    .entry(seg.block_id)
                                    .or_insert(0) += seg.cipher_len;
                            }
                            let _ = save_vault_index(s);
                            removed_name = Some(removed.name);
                        }
                    }
                }
                if let Some(name) = removed_name {
                    bump_vault_revision();
                    self.sync_from_session();
                    self.status = format!("Deleted {}.", name);
                    ctx.play_sound("button_click");
                }
                Task::none()
            }
            LockerMsg::VacuumClicked => {
                let info = session_slot().lock().ok().and_then(|g| {
                    let s = g.as_ref()?;
                    let dead: u64 = s.index.dead_bytes_per_block.values().sum();
                    Some((s.vault_dir.clone(), s.index.clone(), dead))
                });
                let Some((v_dir, idx_clone, dead)) = info else {
                    return Task::none();
                };
                if dead == 0 {
                    self.status = "No dead space to vacuum!".to_string();
                    return Task::none();
                }
                self.status = "Starting Atomic Vacuum...".to_string();
                ctx.play_sound("button_click");
                Self::start_vacuum_task(v_dir, idx_clone)
            }

            LockerMsg::PickerFinished(kind, Err(err)) => {
                match kind {
                    PickerKind::SetupVaultFolder | PickerKind::SetupUsbFolder => {
                        self.setup_status = err;
                    }
                    _ => {
                        self.status = err;
                    }
                }
                Task::none()
            }
            LockerMsg::PickerFinished(_kind, Ok(None)) => Task::none(),
            LockerMsg::PickerFinished(kind, Ok(Some(chosen))) => match kind {
                PickerKind::SetupVaultFolder => {
                    self.vault_dir = chosen.clone();
                    save_app_config(&chosen);
                    self.setup_status.clear();
                    Task::none()
                }
                PickerKind::SetupUsbFolder => {
                    self.setup_usb_dir = chosen;
                    self.setup_status.clear();
                    Task::none()
                }
                PickerKind::AddFile => {
                    let src_path = PathBuf::from(&chosen);
                    let info = session_slot().lock().ok().and_then(|g| {
                        let s = g.as_ref()?;
                        let phys = calculate_vault_physical_bytes(&s.vault_dir);
                        let max_b = s.index.max_size_gb.saturating_mul(1024 * 1024 * 1024);
                        Some((s.vault_dir.clone(), s.dek, s.index.next_block_id, phys, max_b))
                    });
                    let Some((v_dir, dek, next_blk, phys_bytes, max_bytes)) = info else {
                        return Task::none();
                    };
                    let file_len = src_path.metadata().map(|m| m.len()).unwrap_or(0);
                    let est_cipher_len =
                        file_len + ((file_len / (CHUNK_SIZE as u64)) + 1) * (TAG_SIZE as u64);
                    if phys_bytes + est_cipher_len > max_bytes {
                        self.status = "Locker full, increase size or delete files!".to_string();
                        return Task::none();
                    }
                    let fname = src_path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "file.bin".to_string());
                    self.status = format!("Encrypting {}...", fname);
                    Self::start_encrypt_task(v_dir, dek, next_blk, src_path, fname, None, None)
                }
                PickerKind::CopyDest(idx) => {
                    let info = session_slot().lock().ok().and_then(|g| {
                        let s = g.as_ref()?;
                        let entry = s.index.files.get(idx)?.clone();
                        Some((s.vault_dir.clone(), s.dek, entry))
                    });
                    let Some((v_dir, dek, entry)) = info else {
                        return Task::none();
                    };
                    let leaf = Path::new(&entry.name)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| entry.name.clone());
                    let dst = PathBuf::from(&chosen).join(leaf);
                    self.status = format!("Decrypting {}...", entry.name);
                    Self::start_extract_task(v_dir, dek, entry, dst, false)
                }
                PickerKind::ReplaceFile(idx) => {
                    let src_path = PathBuf::from(&chosen);
                    let info = session_slot().lock().ok().and_then(|g| {
                        let s = g.as_ref()?;
                        let entry = s.index.files.get(idx)?.clone();
                        let phys = calculate_vault_physical_bytes(&s.vault_dir);
                        let max_b = s.index.max_size_gb.saturating_mul(1024 * 1024 * 1024);
                        Some((
                            s.vault_dir.clone(),
                            s.dek,
                            s.index.next_block_id,
                            entry.name,
                            phys,
                            max_b,
                        ))
                    });
                    let Some((v_dir, dek, next_blk, name, phys_b, max_b)) = info else {
                        return Task::none();
                    };
                    let new_len = src_path.metadata().map(|m| m.len()).unwrap_or(0);
                    if phys_b + new_len > max_b {
                        self.status =
                            "Locker full! Increase max size, delete files, or Vacuum.".to_string();
                        return Task::none();
                    }
                    self.status = format!("Replacing {}...", name);
                    Self::start_encrypt_task(
                        v_dir,
                        dek,
                        next_blk,
                        src_path,
                        name,
                        Some(idx),
                        None,
                    )
                }
            },

            LockerMsg::WorkerProgress(_pct, msg) => {
                self.status = msg;
                Task::none()
            }
            LockerMsg::AddDone(Ok(new_entry)) => {
                if let Ok(mut guard) = session_slot().lock() {
                    if let Some(s) = guard.as_mut() {
                        if let Some(last_seg) = new_entry.segments.last() {
                            s.index.next_block_id = s.index.next_block_id.max(last_seg.block_id);
                        }
                        s.index.files.push(new_entry.clone());
                        let _ = save_vault_index(s);
                    }
                }
                bump_vault_revision();
                self.sync_from_session();
                self.status = format!("Added {} to vault.", new_entry.name);
                Task::none()
            }
            LockerMsg::AddDone(Err(e)) => {
                self.status = format!("Add failed: {}", e);
                Task::none()
            }
            LockerMsg::ReplaceDone(Ok((target_idx, updated_entry))) => {
                if let Ok(mut guard) = session_slot().lock() {
                    if let Some(s) = guard.as_mut() {
                        if let Some(last_seg) = updated_entry.segments.last() {
                            s.index.next_block_id = s.index.next_block_id.max(last_seg.block_id);
                        }
                        if target_idx < s.index.files.len() {
                            let old = std::mem::replace(
                                &mut s.index.files[target_idx],
                                updated_entry.clone(),
                            );
                            for seg in old.segments {
                                *s.index
                                    .dead_bytes_per_block
                                    .entry(seg.block_id)
                                    .or_insert(0) += seg.cipher_len;
                            }
                            let _ = save_vault_index(s);
                        }
                    }
                }
                bump_vault_revision();
                self.sync_from_session();
                self.status = format!("Replaced {} in vault.", updated_entry.name);
                Task::none()
            }
            LockerMsg::ReplaceDone(Err(e)) => {
                self.status = format!("Replace failed: {}", e);
                Task::none()
            }
            LockerMsg::ExtractDone(Ok((path, open_in_app))) => {
                if open_in_app {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    self.status = format!("Opened in RAM: {}", name);
                    open_in_default_app(&path);
                } else {
                    self.status = format!("Copied to {}", path.display());
                }
                Task::none()
            }
            LockerMsg::ExtractDone(Err(e)) => {
                self.status = format!("Decrypt failed: {}", e);
                Task::none()
            }
            LockerMsg::VacuumDone(Ok(compacted_index)) => {
                if let Ok(mut guard) = session_slot().lock() {
                    if let Some(s) = guard.as_mut() {
                        s.index = compacted_index;
                        let _ = save_vault_index(s);
                    }
                }
                bump_vault_revision();
                self.sync_from_session();
                self.status = "Atomic Vacuum complete! Dead space reclaimed.".to_string();
                Task::none()
            }
            LockerMsg::VacuumDone(Err(e)) => {
                self.status = format!("Vacuum failed: {}", e);
                Task::none()
            }
        }
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        match self.screen {
            Screen::Setup => self.view_setup(tokens),
            Screen::Locked => self.view_locked(tokens),
            Screen::Unlocked => self.view_unlocked(tokens),
        }
    }

    fn subscription(&self, drawer_open: bool) -> Subscription<Self::Message> {
        if !drawer_open {
            return Subscription::none();
        }
        Subscription::run(locker_usb_watch_stream)
    }

    fn shutdown(&mut self) {
        lock_and_wipe_session_ram();
        zeroize_string(&mut self.unlock_pin);
        zeroize_string(&mut self.setup_pin);
    }
}

impl LockerTab {
    fn view_setup<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, LockerMsg> {
        let vault_lbl = if self.vault_dir.is_empty() {
            "Vault Folder: None".to_string()
        } else {
            format!("Vault Folder: {}", self.vault_dir)
        };
        let usb_lbl = if self.setup_usb_dir.is_empty() {
            "USB Stick: None".to_string()
        } else {
            format!("USB Stick: {}", self.setup_usb_dir)
        };

        let mut col = column![
            section_header(tokens, "INITIALIZE QUANTUM LOCKER"),
            plan_fmt_btn(
                tokens,
                text("1. Select Vault Folder").size(tokens.fs(12.0)),
                false,
                LockerMsg::PickSetupVaultFolder,
            )
            .width(Length::Fill),
            subnote(tokens, vault_lbl),
            plan_fmt_btn(
                tokens,
                text("2. Select Mounted USB Stick").size(tokens.fs(12.0)),
                false,
                LockerMsg::PickSetupUsbFolder,
            )
            .width(Length::Fill),
            subnote(tokens, usb_lbl),
            themed_input(
                tokens,
                "Max Locker Size in GB (e.g. 50)",
                &self.setup_max_gb,
                LockerMsg::SetupMaxGbChanged,
            ),
            themed_input(
                tokens,
                "4-Digit Master PIN...",
                &self.setup_pin,
                LockerMsg::SetupPinChanged,
            )
            .secure(true)
            .on_submit(LockerMsg::CreateVault)
            .id(WidgetId::new(LOCKER_SETUP_PIN_INPUT_ID)),
            plan_fmt_btn(
                tokens,
                container(text("Create Quantum Vault").size(tokens.fs(12.0)))
                    .width(Length::Fill)
                    .align_x(Alignment::Center),
                true,
                LockerMsg::CreateVault,
            )
            .width(Length::Fill),
        ]
        .spacing(10)
        .width(Length::Fill);

        if !self.setup_status.is_empty() {
            col = col.push(subnote(tokens, &self.setup_status));
        }

        themed_scrollable(tokens, col).height(Length::Fill).into()
    }

    fn view_locked<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, LockerMsg> {
        let usb_status_text = match &self.detected_keyfile {
            Some(path) => format!("USB Keyfile Ready:\n{}", path.display()),
            None => "Insert USB Keyfile (.lily_master.key)...".to_string(),
        };

        let mut col = column![
            heading(tokens, "QUANTUM LOCKER"),
            text(usb_status_text)
                .size(tokens.fs(11.0))
                .color(tokens.fg_muted())
                .align_x(alignment::Horizontal::Center),
        ]
        .spacing(12)
        .align_x(Alignment::Center)
        .width(Length::Fill);

        if self.detected_keyfile.is_some() {
            col = col.push(
                themed_input(
                    tokens,
                    "Enter 4-Digit PIN",
                    &self.unlock_pin,
                    LockerMsg::UnlockPinChanged,
                )
                .secure(true)
                .align_x(alignment::Horizontal::Center)
                .id(WidgetId::new(LOCKER_PIN_INPUT_ID))
                .width(Length::Fill),
            );
        }

        if !self.lock_error.is_empty() {
            col = col.push(
                text(&self.lock_error)
                    .size(tokens.fs(11.0))
                    .color(tokens.fg_muted())
                    .align_x(alignment::Horizontal::Center),
            );
        }

        col = col.push(
            container(
                plan_fmt_btn(
                    tokens,
                    text("Change / Setup Vault Folder").size(tokens.fs(12.0)),
                    false,
                    LockerMsg::OpenSetup,
                )
                .width(Length::Fill)
                .align_x(Alignment::Center),
            )
            .padding(iced::Padding {
                top: 4.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            })
            .width(Length::Fill),
        );

        container(col)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .align_y(alignment::Vertical::Center)
            .into()
    }

    fn view_unlocked<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, LockerMsg> {
        let max_bytes = self.max_size_gb.saturating_mul(1024 * 1024 * 1024);
        let frac = if max_bytes > 0 {
            (self.phys_bytes as f32 / max_bytes as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let dead_pct = if self.phys_bytes > 0 {
            (self.dead_bytes as f64 / self.phys_bytes as f64) * 100.0
        } else {
            0.0
        };

        let top_row = row![
            section_header(tokens, "VAULT"),
            Space::new().width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("Vacuum").size(tokens.fs(11.0)),
                self.dead_bytes > 0,
                LockerMsg::VacuumClicked,
            ),
            destructive_btn(tokens, "Lock", LockerMsg::LockNow),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let mut col = column![
            top_row,
            progress_bar(0.0..=1.0, frac)
                .girth(8)
                .style(tokens.progress_style()),
        ]
        .spacing(8)
        .width(Length::Fill)
        .height(Length::Fill);

        if self.editing_cap {
            col = col.push(
                row![
                    themed_input(
                        tokens,
                        "Max GB...",
                        &self.cap_edit_input,
                        LockerMsg::CapEditChanged,
                    )
                    .on_submit(LockerMsg::SaveCapLimit)
                    .id(WidgetId::new(LOCKER_CAP_INPUT_ID))
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("Save Limit").size(tokens.fs(12.0)),
                        true,
                        LockerMsg::SaveCapLimit,
                    ),
                    destructive_btn(tokens, "×", LockerMsg::CancelCapEdit),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            );
        } else {
            let cap_text = format!(
                "{} / {} GB ({:.0}% dead)",
                format_bytes(self.phys_bytes),
                self.max_size_gb,
                dead_pct
            );
            col = col.push(
                mouse_area(subnote(tokens, cap_text)).on_press(LockerMsg::CapLabelPressed),
            );
        }

        col = col.push(
            search_bar(
                tokens,
                "Filter vault files...",
                &self.search_query,
                Some(LOCKER_SEARCH_INPUT_ID),
                LockerMsg::SearchChanged,
                None,
            ),
        );

        let q = self.search_query.trim().to_lowercase();
        let mut list_col = column![].spacing(6).width(Length::Fill);
        let mut shown = 0usize;

        for entry in &self.files {
            if !q.is_empty() && !entry.name.to_lowercase().contains(&q) {
                continue;
            }
            shown += 1;
            let row_btn = fav_item_btn(
                tokens,
                row![
                    text(&entry.name)
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    subnote(tokens, format_bytes(entry.original_size)),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
                false,
                LockerMsg::OpenVaultFile(entry.idx),
            )
            .width(Length::Fill);

            list_col = list_col.push(
                mouse_area(row_btn).on_right_press(LockerMsg::OpenFileMenu(entry.idx)),
            );
        }

        if shown == 0 {
            let empty_msg = if self.files.is_empty() {
                "Vault is empty.\nClick '+ Add File to Vault' below!"
            } else {
                "No matching vault files."
            };
            list_col = list_col.push(
                container(
                    text(empty_msg)
                        .size(tokens.fs(11.0))
                        .color(tokens.fg_muted())
                        .align_x(alignment::Horizontal::Center),
                )
                .width(Length::Fill)
                .padding([20, 8])
                .align_x(alignment::Horizontal::Center),
            );
        }

        col = col
            .push(
                themed_scrollable(tokens, list_col)
                    .height(Length::Fill)
                    .width(Length::Fill),
            )
            .push(subnote(tokens, &self.status))
            .push(
                plan_fmt_btn(
                    tokens,
                    container(text("+ Add File to Vault").size(tokens.fs(12.0)))
                        .width(Length::Fill)
                        .align_x(Alignment::Center),
                    true,
                    LockerMsg::AddFileClicked,
                )
                .width(Length::Fill),
            );

        let base: Element<'a, LockerMsg> = col.into();

        if let Some(menu_idx) = self.file_menu_idx {
            if let Some(entry) = self.files.iter().find(|f| f.idx == menu_idx) {
                let dismiss = mouse_area(
                    Space::new()
                        .width(Length::Fill)
                        .height(Length::Fill),
                )
                .on_press(LockerMsg::CloseFileMenu);

                let card = popover_card(
                    tokens,
                    column![
                        row![
                            text(&entry.name)
                                .size(tokens.fs(12.0))
                                .color(tokens.accent2(1.0))
                                .width(Length::Fill),
                            line_del_btn(
                                tokens,
                                "×",
                                LockerMsg::CloseFileMenu,
                            ),
                        ]
                        .align_y(Alignment::Center),
                        subnote(tokens, format_bytes(entry.original_size)),
                        fav_item_btn(
                            tokens,
                            text("Copy to Host...").size(tokens.fs(12.0)),
                            false,
                            LockerMsg::CopyToHostClicked(menu_idx),
                        )
                        .width(Length::Fill),
                        fav_item_btn(
                            tokens,
                            text("Replace from RAM Edit").size(tokens.fs(12.0)),
                            false,
                            LockerMsg::ReplaceFromRamClicked(menu_idx),
                        )
                        .width(Length::Fill),
                        fav_item_btn(
                            tokens,
                            text("Replace with File...").size(tokens.fs(12.0)),
                            false,
                            LockerMsg::ReplaceWithFileClicked(menu_idx),
                        )
                        .width(Length::Fill),
                        destructive_btn(
                            tokens,
                            "Delete from Vault",
                            LockerMsg::DeleteFromVaultClicked(menu_idx),
                        )
                        .width(Length::Fill),
                    ]
                    .spacing(5),
                    240.0,
                );

                let overlay = container(mouse_area(card))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(alignment::Horizontal::Center)
                    .align_y(alignment::Vertical::Center);

                return stack![base, dismiss, overlay].into();
            }
        }

        base
    }
}

struct KillChildOnDrop(Option<Child>);

impl Drop for KillChildOnDrop {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Event-driven USB / block mount watcher (UDisks2 system D-Bus signals with `udevadm` fallback).
fn locker_usb_watch_stream() -> impl iced::futures::Stream<Item = LockerMsg> {
    stream::channel(
        16,
        |mut output: iced::futures::channel::mpsc::Sender<LockerMsg>| async move {
            if let Ok(conn) = zbus::Connection::system().await {
                if let Ok(builder) = zbus::MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .sender("org.freedesktop.UDisks2")
                {
                    let rule = builder.build();
                    if let Ok(mut msg_stream) =
                        zbus::MessageStream::for_match_rule(rule, &conn, Some(32)).await
                    {
                        while let Some(msg_res) = msg_stream.next().await {
                            let Ok(msg) = msg_res else {
                                continue;
                            };
                            let hdr = msg.header();
                            let path = hdr.path().map(|p| p.as_str()).unwrap_or("");
                            let member = hdr.member().map(|m| m.as_str()).unwrap_or("");
                            if path.starts_with("/org/freedesktop/UDisks2")
                                && matches!(
                                    member,
                                    "InterfacesAdded" | "InterfacesRemoved" | "PropertiesChanged"
                                )
                            {
                                if output.send(LockerMsg::UsbMountEvent).await.is_err() {
                                    break;
                                }
                            }
                        }
                        return;
                    }
                }
            }

            // Fallback: udevadm block monitor (killed cleanly on subscription drop)
            if bin_exists("udevadm") {
                let (async_tx, mut async_rx) =
                    iced::futures::channel::mpsc::channel::<()>(16);
                let mut cmd = Command::new("udevadm");
                cmd.args(["monitor", "--udev", "--subsystem-match=block"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());
                if let Ok(mut child) = cmd.spawn() {
                    let stdout = child.stdout.take();
                    let _guard = KillChildOnDrop(Some(child));
                    if let Some(out) = stdout {
                        std::thread::spawn(move || {
                            let reader = BufReader::new(out);
                            let mut tx = async_tx;
                            for line in reader.lines().map_while(Result::ok) {
                                if line.contains("UDEV")
                                    && (line.contains(" add ")
                                        || line.contains(" remove ")
                                        || line.contains(" change "))
                                {
                                    let _ = tx.try_send(());
                                }
                            }
                        });
                        while async_rx.next().await.is_some() {
                            if output.send(LockerMsg::UsbMountEvent).await.is_err() {
                                break;
                            }
                        }
                        return;
                    }
                }
            }

            iced::futures::future::pending::<()>().await;
        },
    )
}

pub fn init() {
    register_vault_bridge(load_or_create_passwords_file, save_passwords_file);
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(LockerTab::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "lily_iced_locker_{}_{}_{}",
            label,
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn gtk_vault_roundtrip_arbitrary_keyfile_and_streaming_crypto() {
        let vault_dir = temp_dir("vault_roundtrip");
        let usb_dir = temp_dir("usb_key");

        // Arbitrary raw 64-byte binary keyfile (non-UTF-8, matching GTK generate_quantum_bytes(64))
        let mut raw_key = Vec::with_capacity(64);
        for i in 0u8..64 {
            raw_key.push(i.wrapping_mul(7).wrapping_add(0x80));
        }
        let key_path = usb_dir.join(KEYFILE_NAME);
        fs::write(&key_path, &raw_key).unwrap();

        let dek = [0x42u8; 32];
        let kek_salt = [0x11u8; 16];
        let pin = "7391";
        let kek = derive_kek(&raw_key, pin, &kek_salt).unwrap();
        let dek_wrap_nonce = [0x22u8; 12];
        let wrapped_dek = Aes256Gcm::new((&kek).into())
            .encrypt(Nonce::from_slice(&dek_wrap_nonce), dek.as_ref())
            .unwrap();

        // Encrypt a multi-chunk (> 1 MB) payload + a 0-byte payload
        let src_big = vault_dir.join("big.bin");
        let mut big_data = vec![0x5Au8; CHUNK_SIZE + 12345];
        for (i, b) in big_data.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        fs::write(&src_big, &big_data).unwrap();

        let mut next_blk = 1u32;
        let big_entry = stream_encrypt_file_to_blocks(
            &vault_dir,
            &dek,
            &mut next_blk,
            &src_big,
            "big.bin".to_string(),
            |_, _| {},
        )
        .unwrap();

        let empty_entry =
            encrypt_bytes_to_blocks(&vault_dir, &dek, &mut next_blk, b"", "empty.txt".to_string())
                .unwrap();

        let mut index = VaultIndex::default();
        index.next_block_id = next_blk;
        index.files.push(big_entry.clone());
        index.files.push(empty_entry.clone());

        let sess = UnlockedSession {
            vault_dir: vault_dir.clone(),
            dek,
            kek_salt,
            dek_wrap_nonce,
            wrapped_dek,
            requires_pin: true,
            index,
        };
        save_vault_index(&sess).unwrap();
        drop(sess);

        // Unlock using exact GTK header + raw binary keyfile + PIN
        unlock_vault_with_key_blocking(&vault_dir, &key_path, pin).unwrap();
        let unlocked_guard = session_slot().lock().unwrap();
        let unlocked = unlocked_guard.as_ref().unwrap();
        assert_eq!(unlocked.files_len_for_test(), 2);

        let dst_big = vault_dir.join("out_big.bin");
        stream_decrypt_file_from_blocks(
            &vault_dir,
            &unlocked.dek,
            &unlocked.index.files[0],
            &dst_big,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(fs::read(&dst_big).unwrap(), big_data);

        let empty_bytes =
            decrypt_entry_to_bytes(&vault_dir, &unlocked.dek, &unlocked.index.files[1]).unwrap();
        assert!(empty_bytes.is_empty());
        drop(unlocked_guard);

        // Wrong PIN fails cleanly
        assert!(unlock_vault_with_key_blocking(&vault_dir, &key_path, "0000").is_err());

        // Test bridge: load_or_create_passwords_file + save_passwords_file
        unlock_vault_with_key_blocking(&vault_dir, &key_path, pin).unwrap();
        assert_eq!(load_or_create_passwords_file().unwrap(), "");
        save_passwords_file("GitHub | lily | secret123\n").unwrap();
        assert_eq!(
            load_or_create_passwords_file().unwrap(),
            "GitHub | lily | secret123\n"
        );

        lock_and_wipe_session_ram();
        assert_eq!(load_or_create_passwords_file().unwrap_err(), "LOCKED");

        let _ = fs::remove_dir_all(&vault_dir);
        let _ = fs::remove_dir_all(&usb_dir);
    }

    impl UnlockedSession {
        fn files_len_for_test(&self) -> usize {
            self.index.files.len()
        }
    }

    #[test]
    fn unescapes_proc_mount_spaces() {
        assert_eq!(
            unescape_proc_mount_field("/run/media/lily/My\\040USB\\040Drive"),
            "/run/media/lily/My USB Drive"
        );
    }
}
