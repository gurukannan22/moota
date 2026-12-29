use crate::folder::{is_ascii_digits, FolderLock};
use aes::Aes256;
use aes_gcm::{
    aead::{consts::U16, generic_array::GenericArray, AeadInPlace, KeyInit},
    AesGcm, Tag,
};
use anyhow::{bail, Context, Result};
use flate2::read::ZlibDecoder;
use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use sha2::Sha256;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use zeroize::Zeroize;

type HmacSha256 = Hmac<Sha256>;
const MAX_ENCRYPTED: u64 = 3 * 1024 * 1024 * 1024;
const MAX_PLAIN: u64 = 12 * 1024 * 1024 * 1024;
const OPEN_DATABASE_ERROR: &str =
    "Could not open the WhatsApp database. Check the backup and try again.";
const SAVE_WORKING_FILE_ERROR: &str =
    "Could not save the private working file. Check folder access and free space, then try again.";
const REMOVE_WORKING_FILE_ERROR: &str =
    "Could not remove the private working file. Close other apps that use this folder and try again.";
const CHECK_LEFTOVERS_ERROR: &str =
    "Could not check unfinished WhatsApp files. Check folder access and try again.";
const REMOVE_LEFTOVER_ERROR: &str =
    "Could not remove an unfinished WhatsApp file. Close other apps that use this folder and try again.";
const DATABASE_TOO_LARGE_ERROR: &str = "The WhatsApp database is too large to open safely.";

/// A WhatsApp backup key. Its bytes are wiped when the value is dropped.
pub struct Key([u8; 32]);

impl Key {
    pub fn parse(input: &str) -> Result<Self> {
        let mut bytes = Secret([0u8; 32]);
        let mut high = None;
        let mut count = 0usize;
        for b in input.bytes() {
            if b == b' ' || b == b'-' || b == b'\n' || b == b'\r' || b == b'\t' {
                continue;
            }
            let nibble = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => bail!(
                    "The key has a character that is not hexadecimal. Check the key and try again."
                ),
            };
            if count >= 64 {
                bail!("The key must contain 64 hexadecimal digits. Check the key and try again.");
            }
            if let Some(h) = high.take() {
                bytes.0[count / 2] = h << 4 | nibble;
            } else {
                high = Some(nibble);
            }
            count += 1;
        }
        if count != 64 {
            bail!("The key must contain 64 hexadecimal digits. Check the key and try again.");
        }
        let mut key_bytes = [0u8; 32];
        key_bytes.copy_from_slice(&bytes.0);
        Ok(Self(key_bytes))
    }
}
impl Drop for Key {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

pub(crate) struct PlainFile {
    pub path: PathBuf,
    removed: bool,
}
impl PlainFile {
    fn remove_paths(&self) -> std::io::Result<()> {
        let mut first_error = remove_if_present(&self.path).err();
        for suffix in ["-journal", "-wal", "-shm"] {
            let mut sidecar = self.path.as_os_str().to_os_string();
            sidecar.push(suffix);
            if let Err(error) = remove_if_present(Path::new(&sidecar)) {
                first_error.get_or_insert(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub(crate) fn remove(mut self) -> Result<()> {
        let result = self.remove_paths();
        // Mark removed so Drop does not retry a delete that already ran.
        self.removed = true;
        result.context(REMOVE_WORKING_FILE_ERROR)
    }
}
impl Drop for PlainFile {
    fn drop(&mut self) {
        if !self.removed {
            let _ = self.remove_paths();
        }
    }
}
fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) fn decrypt(
    folder: &Path,
    encrypted: &Path,
    key: &Key,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<PlainFile> {
    decrypt_with_limit(folder, encrypted, key, stop, MAX_PLAIN)
}

fn decrypt_with_limit(
    folder: &Path,
    encrypted: &Path,
    key: &Key,
    stop: &std::sync::atomic::AtomicBool,
    plain_limit: u64,
) -> Result<PlainFile> {
    let metadata = fs::metadata(encrypted)
        .context("Could not read the WhatsApp backup. Check the file and try again.")?;
    if metadata.len() > MAX_ENCRYPTED {
        bail!("This WhatsApp backup is too large to open safely.");
    }
    let capacity = usize::try_from(metadata.len())
        .map_err(|_| anyhow::anyhow!("This WhatsApp backup is too large to open safely."))?;
    let mut raw = SecretVec(Vec::with_capacity(capacity));
    File::open(encrypted)
        .context("Could not read the WhatsApp backup. Check the file and try again.")?
        .take(MAX_ENCRYPTED + 1)
        .read_to_end(&mut raw.0)
        .context("Could not read the WhatsApp backup. Check the file and try again.")?;
    if raw.0.len() as u64 > MAX_ENCRYPTED {
        bail!("This WhatsApp backup is too large to open safely.");
    }
    check_stop(stop)?;
    if raw.0.is_empty() {
        bail!("This WhatsApp backup is cut short. Check the file and try again.");
    }
    let extension = encrypted.extension().and_then(|e| e.to_str()).unwrap_or("");
    if extension.eq_ignore_ascii_case("crypt12") || extension.eq_ignore_ascii_case("crypt14") {
        bail!("This is an older WhatsApp backup kind. It needs a different key file.");
    }
    let mut offset = 1usize;
    if raw.0.get(offset) == Some(&1) {
        offset += 1;
    }
    let header_end = offset
        .checked_add(raw.0[0] as usize)
        .ok_or_else(|| anyhow::anyhow!("The WhatsApp backup header is damaged."))?;
    if header_end > raw.0.len() {
        bail!("This WhatsApp backup is cut short. Check the file and try again.");
    }
    let iv = parse_header(&raw.0[offset..header_end])?;
    let (cipher_start, cipher_end) = authenticated_decrypt_layout(&mut raw.0, header_end, &iv, key).ok_or_else(|| anyhow::anyhow!("The key is wrong or this WhatsApp backup is damaged. Check the key and backup and try again."))?;
    check_stop(stop)?;
    let unfinished = folder.join("Unfinished");
    fs::create_dir_all(&unfinished)
        .context("Could not prepare the export. Check folder access and try again.")?;
    let (path, mut file) = create_private_file(&unfinished)?;
    let plain_file = PlainFile {
        path,
        removed: false,
    };
    if raw.0[cipher_start..cipher_end].starts_with(b"SQLite format 3\0") {
        if (cipher_end - cipher_start) as u64 > plain_limit {
            bail!("{DATABASE_TOO_LARGE_ERROR}");
        }
        check_stop(stop)?;
        file.write_all(&raw.0[cipher_start..cipher_end])
            .context(SAVE_WORKING_FILE_ERROR)?;
    } else {
        let mut decoder = ZlibDecoder::new(&raw.0[cipher_start..cipher_end]);
        copy_checked(&mut decoder, &mut file, plain_limit, stop)?;
    }
    check_stop(stop)?;
    file.sync_all().context(SAVE_WORKING_FILE_ERROR)?;
    Ok(plain_file)
}

fn authenticated_decrypt_layout(
    raw: &mut [u8],
    header_end: usize,
    iv: &[u8; 16],
    key: &Key,
) -> Option<(usize, usize)> {
    for checksum in [true, false] {
        let end = if checksum {
            if raw.len() < header_end.checked_add(32)?.checked_add(16)? {
                continue;
            }
            let payload_end = raw.len().checked_sub(16)?;
            let expected = Md5::digest(&raw[..payload_end]);
            if expected.as_slice() != &raw[payload_end..] {
                continue;
            }
            payload_end
        } else {
            raw.len()
        };
        if end < header_end.checked_add(16)? {
            continue;
        }
        let tag_start = end.checked_sub(16)?;
        let nonce = GenericArray::<u8, U16>::from_slice(iv);
        let key_bytes = derive_key(key)?;
        let cipher = AesGcm::<Aes256, U16>::new_from_slice(&key_bytes.0).ok()?;
        let (prefix, suffix) = raw.split_at_mut(tag_start);
        let tag = Tag::from_slice(&suffix[..end - tag_start]);
        // GCM validates the tag before changing the ciphertext buffer.
        let result = cipher.decrypt_in_place_detached(nonce, b"", &mut prefix[header_end..], tag);
        if result.is_ok() {
            return Some((header_end, tag_start));
        }
    }
    None
}
fn derive_key(key: &Key) -> Option<Secret<[u8; 32]>> {
    let mut first = <HmacSha256 as Mac>::new_from_slice(&[0; 32]).ok()?;
    first.update(&key.0);
    let mut intermediate = first.finalize().into_bytes();
    let mut intermediate_guard = Secret([0u8; 32]);
    intermediate_guard.0.copy_from_slice(&intermediate);
    intermediate.zeroize();
    let mut second = <HmacSha256 as Mac>::new_from_slice(&intermediate_guard.0).ok()?;
    second.update(b"backup encryption");
    second.update(&[1]);
    let mut output = second.finalize().into_bytes();
    let mut key_guard = Secret([0u8; 32]);
    key_guard.0.copy_from_slice(&output);
    output.zeroize();
    Some(key_guard)
}

fn check_stop(stop: &std::sync::atomic::AtomicBool) -> Result<()> {
    if stop.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(crate::adb::Error::Stopped.into());
    }
    Ok(())
}
fn copy_checked(
    reader: &mut impl Read,
    writer: &mut impl Write,
    limit: u64,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<()> {
    let mut total = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        check_stop(stop)?;
        let read = reader.read(&mut buffer).context(OPEN_DATABASE_ERROR)?;
        if read == 0 {
            return Ok(());
        }
        total = total
            .checked_add(read as u64)
            .ok_or_else(|| anyhow::anyhow!(DATABASE_TOO_LARGE_ERROR))?;
        if total > limit {
            bail!("{DATABASE_TOO_LARGE_ERROR}");
        }
        writer
            .write_all(&buffer[..read])
            .context(SAVE_WORKING_FILE_ERROR)?;
    }
}
struct Secret<T: AsMut<[u8]>>(T);
impl<T: AsMut<[u8]>> Drop for Secret<T> {
    fn drop(&mut self) {
        self.0.as_mut().zeroize();
    }
}
struct SecretVec(Vec<u8>);
impl Drop for SecretVec {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}
fn create_private_file(dir: &Path) -> Result<(PathBuf, File)> {
    for n in 0u64..u64::MAX {
        let path = dir.join(format!("whatsapp-{n}.db"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e).context(
                    "Could not create a private working file. Check folder access and try again.",
                )
            }
        }
    }
    bail!("Could not create a private working file. Check folder access and try again.")
}

enum LeftoverKind {
    File,
    Dir,
}

fn leftover_kind(name: &std::ffi::OsStr) -> Option<LeftoverKind> {
    let name = name.to_str()?;
    if let Some(digits) = name.strip_prefix("whatsapp-").and_then(|s| {
        s.strip_suffix(".db")
            .or_else(|| s.strip_suffix(".db-journal"))
            .or_else(|| s.strip_suffix(".db-wal"))
            .or_else(|| s.strip_suffix(".db-shm"))
    }) {
        if is_ascii_digits(digits) {
            return Some(LeftoverKind::File);
        }
    }
    if let Some(digits) = name.strip_prefix("whatsapp-export-") {
        if is_ascii_digits(digits) {
            return Some(LeftoverKind::Dir);
        }
    }
    None
}

fn has_crash_leftovers(dir: &Path) -> Result<bool> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => return Ok(false),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context(CHECK_LEFTOVERS_ERROR),
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context(CHECK_LEFTOVERS_ERROR),
    };
    for item in entries {
        let item = item.context(CHECK_LEFTOVERS_ERROR)?;
        let Some(kind) = leftover_kind(&item.file_name()) else {
            continue;
        };
        let metadata = match fs::symlink_metadata(item.path()) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context(CHECK_LEFTOVERS_ERROR),
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if matches!(
            (kind, metadata.is_file(), metadata.is_dir()),
            (LeftoverKind::File, true, _) | (LeftoverKind::Dir, _, true)
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn clear_crash_leftovers(dir: &Path) -> Result<()> {
    clear_crash_leftovers_in(dir, false)?;
    Ok(())
}

pub(crate) fn clear_leftovers_and_empty_dir(dir: &Path) -> Result<()> {
    clear_crash_leftovers_in(dir, true)?;
    Ok(())
}

/// Removes unlocked WhatsApp working files and half-built export folders from
/// `Unfinished`. Does nothing and creates nothing when none are present or when
/// another job holds the backup-folder lock.
pub fn clear_leftovers(folder: &Path) -> Result<bool> {
    let unfinished = folder.join("Unfinished");
    if !has_crash_leftovers(&unfinished)? {
        return Ok(false);
    }
    let Some(_lock) =
        FolderLock::try_take(folder).map_err(|_| anyhow::anyhow!(REMOVE_LEFTOVER_ERROR))?
    else {
        return Ok(false);
    };
    clear_crash_leftovers_in(&unfinished, true)
}

fn clear_crash_leftovers_in(dir: &Path, remove_if_empty: bool) -> Result<bool> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            bail!("{REMOVE_LEFTOVER_ERROR}");
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context(REMOVE_LEFTOVER_ERROR),
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context(REMOVE_LEFTOVER_ERROR),
    };
    let mut removed_any = false;
    let mut first_error: Option<anyhow::Error> = None;
    for item in entries {
        let item = match item {
            Ok(item) => item,
            Err(error) => {
                first_error.get_or_insert_with(|| {
                    anyhow::Error::new(error).context(REMOVE_LEFTOVER_ERROR)
                });
                break;
            }
        };
        let Some(kind) = leftover_kind(&item.file_name()) else {
            continue;
        };
        let path = item.path();
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                first_error.get_or_insert_with(|| {
                    anyhow::Error::new(error).context(REMOVE_LEFTOVER_ERROR)
                });
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        let result = match kind {
            LeftoverKind::File if metadata.is_file() => fs::remove_file(&path),
            LeftoverKind::Dir if metadata.is_dir() => fs::remove_dir_all(&path),
            _ => continue,
        };
        match result {
            Ok(()) => removed_any = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                first_error.get_or_insert_with(|| {
                    anyhow::Error::new(error).context(REMOVE_LEFTOVER_ERROR)
                });
            }
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    if remove_if_empty && removed_any {
        // Only succeeds when empty, so the person's own files inside Unfinished stay.
        let _ = fs::remove_dir(dir);
    }
    Ok(removed_any)
}

fn parse_header(header: &[u8]) -> Result<[u8; 16]> {
    let mut p = 0usize;
    while p < header.len() {
        let key = varint(header, &mut p)?;
        let field = key >> 3;
        let wire = key & 7;
        if field == 3 && wire == 2 {
            let len = usize::try_from(varint(header, &mut p)?)
                .map_err(|_| anyhow::anyhow!("The WhatsApp backup header is damaged."))?;
            let end = p
                .checked_add(len)
                .ok_or_else(|| anyhow::anyhow!("The WhatsApp backup header is damaged."))?;
            let info = header
                .get(p..end)
                .ok_or_else(|| anyhow::anyhow!("The WhatsApp backup header is damaged."))?;
            let mut q = 0;
            while q < info.len() {
                let k = varint(info, &mut q)?;
                if k >> 3 == 1 && k & 7 == 2 {
                    let n = usize::try_from(varint(info, &mut q)?)
                        .map_err(|_| anyhow::anyhow!("The WhatsApp backup header is damaged."))?;
                    let value = info
                        .get(
                            q..q.checked_add(n).ok_or_else(|| {
                                anyhow::anyhow!("The WhatsApp backup header is damaged.")
                            })?,
                        )
                        .ok_or_else(|| anyhow::anyhow!("The WhatsApp backup header is damaged."))?;
                    if value.len() != 16 {
                        bail!("The WhatsApp backup header is damaged.");
                    }
                    return value
                        .try_into()
                        .map_err(|_| anyhow::anyhow!("The WhatsApp backup header is damaged."));
                }
                skip(info, &mut q, k & 7)?;
            }
            bail!("The WhatsApp backup header is damaged.");
        }
        skip(header, &mut p, wire)?;
    }
    bail!("The WhatsApp backup header is damaged.")
}
fn varint(data: &[u8], p: &mut usize) -> Result<u64> {
    let mut out = 0u64;
    for shift in (0..70).step_by(7) {
        let b = *data
            .get(*p)
            .ok_or_else(|| anyhow::anyhow!("The WhatsApp backup header is damaged."))?;
        *p += 1;
        if shift == 63 && b > 1 {
            bail!("The WhatsApp backup header is damaged.");
        }
        out |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(out);
        }
    }
    bail!("The WhatsApp backup header is damaged.")
}
fn skip(data: &[u8], p: &mut usize, wire: u64) -> Result<()> {
    match wire {
        0 => {
            varint(data, p)?;
        }
        1 => {
            *p = p
                .checked_add(8)
                .ok_or_else(|| anyhow::anyhow!("The WhatsApp backup header is damaged."))?;
        }
        2 => {
            let n = usize::try_from(varint(data, p)?)
                .map_err(|_| anyhow::anyhow!("The WhatsApp backup header is damaged."))?;
            *p = p
                .checked_add(n)
                .ok_or_else(|| anyhow::anyhow!("The WhatsApp backup header is damaged."))?;
        }
        5 => {
            *p = p
                .checked_add(4)
                .ok_or_else(|| anyhow::anyhow!("The WhatsApp backup header is damaged."))?;
        }
        _ => bail!("The WhatsApp backup header is damaged."),
    }
    if *p > data.len() {
        bail!("The WhatsApp backup header is damaged.")
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{parse_header, Key};

    #[test]
    fn key_accepts_separators_and_never_displays_bytes() {
        let grouped = ["0000"; 16].join("-\n");
        let key = Key::parse(&grouped);
        assert!(key.is_ok());
        assert!(Key::parse("not a key")
            .err()
            .is_some_and(|e| e.to_string().contains("character")));
        assert!(Key::parse("00")
            .err()
            .is_some_and(|e| e.to_string().contains("64 hexadecimal digits")));
    }

    #[test]
    fn header_reader_finds_nested_iv_and_rejects_truncation() {
        let header = [
            0x1a, 0x12, 0x0a, 0x10, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        ];
        assert_eq!(
            parse_header(&header).expect("test header is valid"),
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
        );
        assert!(parse_header(&header[..header.len() - 1]).is_err());
    }
}

#[cfg(test)]
mod decrypt_tests {
    use super::*;
    use aes::Aes256;
    use aes_gcm::aead::{consts::U16, generic_array::GenericArray, AeadInPlace};
    use aes_gcm::AesGcm;
    use flate2::{write::ZlibEncoder, Compression};
    use hmac::Mac;
    use std::{io::Cursor, sync::atomic::AtomicBool};
    use tempfile::tempdir;

    const KEY_TEXT: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const IV: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

    fn test_encrypt(plain: &[u8], checksum: bool) -> Vec<u8> {
        // Kept separate from derive_key: this fixture follows the documented HMAC steps directly.
        let key: Vec<u8> = (0..32).collect();
        let mut first = <HmacSha256 as Mac>::new_from_slice(&[0; 32]).expect("valid test HMAC key");
        first.update(&key);
        let intermediate = first.finalize().into_bytes();
        let mut second =
            <HmacSha256 as Mac>::new_from_slice(&intermediate).expect("valid test HMAC key");
        second.update(b"backup encryption\x01");
        let derived = second.finalize().into_bytes();
        let cipher = AesGcm::<Aes256, U16>::new_from_slice(&derived).expect("valid test AES key");
        let mut body = plain.to_vec();
        let tag = cipher
            .encrypt_in_place_detached(GenericArray::<u8, U16>::from_slice(&IV), b"", &mut body)
            .expect("test encryption succeeds");
        let header = [
            0x1a, 0x12, 0x0a, 0x10, IV[0], IV[1], IV[2], IV[3], IV[4], IV[5], IV[6], IV[7], IV[8],
            IV[9], IV[10], IV[11], IV[12], IV[13], IV[14], IV[15],
        ];
        let mut out = vec![header.len() as u8];
        out.extend_from_slice(&header);
        out.extend_from_slice(&body);
        out.extend_from_slice(&tag);
        if checksum {
            let digest = Md5::digest(&out);
            out.extend_from_slice(&digest);
        }
        out
    }

    fn check_file_in(dir: &Path, bytes: &[u8], key_text: &str, limit: u64) -> Result<Vec<u8>> {
        let input = dir.join("test.crypt15");
        fs::write(&input, bytes).expect("write fixture");
        let key = Key::parse(key_text).expect("test key");
        match decrypt_with_limit(dir, &input, &key, &AtomicBool::new(false), limit) {
            Ok(plain) => {
                let data = fs::read(&plain.path)?;
                drop(plain);
                assert!(fs::read_dir(dir.join("Unfinished"))
                    .map(|mut r| r.next().is_none())
                    .unwrap_or(true));
                Ok(data)
            }
            Err(error) => {
                let unfinished = dir.join("Unfinished");
                assert!(!unfinished.exists() || fs::read_dir(unfinished)?.next().is_none());
                Err(error)
            }
        }
    }

    fn check_file(bytes: &[u8], key_text: &str, limit: u64) -> Result<Vec<u8>> {
        let dir = tempdir().expect("test temp folder");
        check_file_in(dir.path(), bytes, key_text, limit)
    }

    #[test]
    fn opens_checksum_and_no_checksum_layouts_and_sqlite_plaintext() {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder
            .write_all(b"invented database bytes")
            .expect("compress fixture");
        let compressed = encoder.finish().expect("finish fixture");
        for checksum in [true, false] {
            assert_eq!(
                check_file(&test_encrypt(&compressed, checksum), KEY_TEXT, 100)
                    .expect("decrypt fixture"),
                b"invented database bytes"
            );
        }
        let sqlite = b"SQLite format 3\0invented";
        assert_eq!(
            check_file(&test_encrypt(sqlite, true), KEY_TEXT, 100).expect("decrypt SQLite fixture"),
            sqlite
        );
    }

    #[test]
    fn bad_key_damage_truncation_and_limit_leave_no_plaintext() {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder
            .write_all(b"long enough authenticated content")
            .expect("compress test bytes");
        let good = test_encrypt(&encoder.finish().expect("finish test bytes"), true);
        let scratch = tempdir().expect("test temp folder");
        let wrong = check_file_in(
            scratch.path(),
            &good,
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            100,
        )
        .expect_err("wrong key refused");
        assert!(!wrong.to_string().contains(KEY_TEXT));
        let mut too_long_header = good.clone();
        too_long_header[0] = 250;
        assert!(check_file_in(scratch.path(), &too_long_header, KEY_TEXT, 100).is_err());
        for index in [1usize, 22, good.len() - 18, good.len() - 1] {
            let mut changed = good.clone();
            changed[index] ^= 0x80;
            assert!(check_file_in(scratch.path(), &changed, KEY_TEXT, 100).is_err());
        }
        for end in 0..good.len() {
            if end == good.len() - 16 {
                continue;
            } // This exact cut is the valid no-checksum layout.
            assert!(check_file_in(scratch.path(), &good[..end], KEY_TEXT, 100).is_err());
        }
        let over_limit =
            check_file_in(scratch.path(), &good, KEY_TEXT, 1).expect_err("unpacked limit enforced");
        assert_eq!(over_limit.to_string(), DATABASE_TOO_LARGE_ERROR);
    }

    #[test]
    fn malformed_key_and_stopped_unpack_return_without_plaintext() {
        for input in [
            "",
            "0",
            "g000000000000000000000000000000000000000000000000000000000000000",
        ] {
            assert!(Key::parse(input).is_err());
        }
        let stop = AtomicBool::new(true);
        let mut output = Vec::new();
        let err = copy_checked(&mut Cursor::new(vec![1u8; 1024]), &mut output, 2048, &stop)
            .expect_err("stop should interrupt unpacking");
        assert!(err
            .downcast_ref::<crate::adb::Error>()
            .is_some_and(|e| matches!(e, crate::adb::Error::Stopped)));
    }

    struct StopAfterFirstRead<'a> {
        stop: &'a AtomicBool,
        sent: bool,
    }
    impl Read for StopAfterFirstRead<'_> {
        fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
            if self.sent {
                return Ok(0);
            }
            output[0] = 7;
            self.sent = true;
            self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(1)
        }
    }

    #[test]
    fn stop_during_unpack_returns_engine_stopped() {
        let stop = AtomicBool::new(false);
        let mut reader = StopAfterFirstRead {
            stop: &stop,
            sent: false,
        };
        let mut output = Vec::new();
        let error =
            copy_checked(&mut reader, &mut output, 20, &stop).expect_err("stop during unpack");
        assert!(matches!(
            error.downcast_ref::<crate::adb::Error>(),
            Some(crate::adb::Error::Stopped)
        ));
        assert_eq!(output, [7]);
    }

    #[test]
    fn copy_checked_distinguishes_read_write_and_limit_errors() {
        struct FailReader;
        impl Read for FailReader {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::InvalidData))
            }
        }
        struct FailWriter;
        impl Write for FailWriter {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(std::io::ErrorKind::WriteZero))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let stop = AtomicBool::new(false);
        let read_error = copy_checked(&mut FailReader, &mut Vec::new(), 100, &stop)
            .expect_err("read failure reported");
        assert_eq!(read_error.to_string(), OPEN_DATABASE_ERROR);
        assert!(read_error
            .chain()
            .any(|cause| cause.downcast_ref::<std::io::Error>().is_some()));

        let write_error = copy_checked(&mut Cursor::new(b"invented"), &mut FailWriter, 100, &stop)
            .expect_err("write failure reported");
        assert_eq!(write_error.to_string(), SAVE_WORKING_FILE_ERROR);
        assert!(write_error
            .chain()
            .any(|cause| cause.downcast_ref::<std::io::Error>().is_some()));

        let limit_error = copy_checked(&mut Cursor::new(b"invented"), &mut Vec::new(), 4, &stop)
            .expect_err("over-limit reported");
        assert_eq!(limit_error.to_string(), DATABASE_TOO_LARGE_ERROR);
    }

    #[test]
    fn plain_file_remove_deletes_sidecars_ignores_missing_and_reports_directory_error() {
        let dir = tempdir().expect("test temp folder");
        let path = dir.path().join("whatsapp-0.db");
        fs::write(&path, b"db").expect("write db");
        for suffix in ["-journal", "-wal", "-shm"] {
            fs::write(dir.path().join(format!("whatsapp-0.db{suffix}")), b"side").expect("sidecar");
        }
        PlainFile {
            path: path.clone(),
            removed: false,
        }
        .remove()
        .expect("remove existing file and sidecars");
        assert!(!path.exists());
        for suffix in ["-journal", "-wal", "-shm"] {
            assert!(!dir.path().join(format!("whatsapp-0.db{suffix}")).exists());
        }

        PlainFile {
            path: path.clone(),
            removed: false,
        }
        .remove()
        .expect("missing file and sidecars are fine");

        fs::create_dir(&path).expect("directory replaces plain file");
        let inside = path.join("keep");
        fs::write(&inside, b"keep").expect("file inside directory");
        let wal = dir.path().join("whatsapp-0.db-wal");
        fs::write(&wal, b"side").expect("wal sidecar");
        let error = PlainFile {
            path: path.clone(),
            removed: false,
        }
        .remove()
        .expect_err("non-empty directory refuses removal");
        assert_eq!(error.to_string(), REMOVE_WORKING_FILE_ERROR);
        assert!(inside.exists());
        assert!(!wal.exists());
    }

    #[test]
    fn crash_cleanup_removes_only_exact_regular_names() {
        let dir = tempdir().expect("test temp folder");
        for name in ["whatsapp-2.db", "whatsapp-3.db-wal", "whatsapp-export-4"] {
            let p = dir.path().join(name);
            if name.ends_with("4") {
                fs::create_dir(p).expect("folder");
            } else {
                fs::write(p, b"x").expect("file");
            }
        }
        fs::write(dir.path().join("whatsapp-x.db"), b"keep").expect("similar file");
        let target = dir.path().join("keep.db");
        fs::write(&target, b"keep").expect("symlink target");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, dir.path().join("whatsapp-5.db")).expect("symlink");
        clear_crash_leftovers(dir.path()).expect("cleanup");
        assert!(dir.path().join("whatsapp-x.db").exists());
        #[cfg(unix)]
        assert!(dir.path().join("whatsapp-5.db").exists());
        assert!(dir.path().join("keep.db").exists());
    }

    #[cfg(unix)]
    #[test]
    fn working_file_can_be_read_only_by_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().expect("test temp folder");
        let (path, _file) = create_private_file(dir.path()).expect("private file");
        let mode = fs::metadata(path).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    fn sorted_names(dir: &Path) -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .expect("list folder")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn clear_leftovers_removes_exact_entries_and_empty_unfinished_only_when_removed() {
        let dir = tempdir().expect("temp folder");
        let unfinished = dir.path().join("Unfinished");
        fs::create_dir(&unfinished).expect("unfinished");
        for name in [
            "whatsapp-1.db",
            "whatsapp-1.db-wal",
            "whatsapp-1.db-shm",
            "whatsapp-1.db-journal",
        ] {
            fs::write(unfinished.join(name), b"leftover").expect("leftover file");
        }
        fs::create_dir(unfinished.join("whatsapp-export-2")).expect("leftover dir");
        fs::write(
            unfinished.join("whatsapp-export-2/index.html"),
            b"half export",
        )
        .expect("leftover page");

        assert!(clear_leftovers(dir.path()).expect("clear leftovers"));
        assert!(!unfinished.exists());

        // Keeps Unfinished when another file remains inside it.
        fs::create_dir(&unfinished).expect("unfinished");
        fs::write(unfinished.join("whatsapp-3.db"), b"leftover").expect("leftover");
        fs::write(unfinished.join("keep.txt"), b"mine").expect("user file");
        assert!(clear_leftovers(dir.path()).expect("clear leftovers"));
        assert!(!unfinished.join("whatsapp-3.db").exists());
        assert_eq!(
            fs::read(unfinished.join("keep.txt")).expect("read"),
            b"mine"
        );

        // An empty Unfinished with nothing removed stays untouched and creates no lock.
        let empty = tempdir().expect("empty temp folder");
        fs::create_dir(empty.path().join("Unfinished")).expect("empty unfinished");
        let before = sorted_names(empty.path());
        assert!(!clear_leftovers(empty.path()).expect("clear empty"));
        assert_eq!(sorted_names(empty.path()), before);
        assert!(empty.path().join("Unfinished").is_dir());
    }

    #[test]
    fn clear_leftovers_keeps_similar_names_wrong_types_and_symlinks() {
        let dir = tempdir().expect("temp folder");
        let unfinished = dir.path().join("Unfinished");
        fs::create_dir(&unfinished).expect("unfinished");
        for name in [
            "whatsapp-x.db",
            "whatsapp-.db",
            "whatsapp-1.db.bak",
            "whatsapp-export-",
            "whatsapp-export-2x",
            "notes.txt",
        ] {
            fs::write(unfinished.join(name), b"keep").expect("similar file");
        }
        fs::create_dir(unfinished.join("whatsapp-8.db")).expect("dir named like db");
        fs::write(unfinished.join("whatsapp-export-9"), b"file").expect("file named like export");
        #[cfg(unix)]
        {
            let target_file = dir.path().join("target.db");
            let target_dir = dir.path().join("target-dir");
            fs::write(&target_file, b"keep-target").expect("target file");
            fs::create_dir(&target_dir).expect("target dir");
            std::os::unix::fs::symlink(&target_file, unfinished.join("whatsapp-5.db"))
                .expect("file symlink");
            std::os::unix::fs::symlink(&target_dir, unfinished.join("whatsapp-export-6"))
                .expect("dir symlink");
        }
        let root_before = sorted_names(dir.path());
        let unfinished_before = sorted_names(&unfinished);

        assert!(!clear_leftovers(dir.path()).expect("clear without leftovers"));
        assert_eq!(sorted_names(dir.path()), root_before);
        assert_eq!(sorted_names(&unfinished), unfinished_before);
        assert!(!dir.path().join("in-use.lock").exists());
    }

    #[test]
    fn clear_leftovers_leaves_every_byte_and_returns_false_when_locked() {
        let dir = tempdir().expect("temp folder");
        let unfinished = dir.path().join("Unfinished");
        fs::create_dir(&unfinished).expect("unfinished");
        fs::write(unfinished.join("whatsapp-1.db"), b"db-bytes").expect("db");
        fs::write(unfinished.join("whatsapp-1.db-wal"), b"wal-bytes").expect("wal");
        fs::create_dir(unfinished.join("whatsapp-export-2")).expect("export dir");
        fs::write(
            unfinished.join("whatsapp-export-2/page.html"),
            b"page-bytes",
        )
        .expect("page");

        let _lock = FolderLock::take(dir.path()).expect("hold lock");
        assert!(!clear_leftovers(dir.path()).expect("locked returns false"));
        assert_eq!(
            fs::read(unfinished.join("whatsapp-1.db")).expect("db"),
            b"db-bytes"
        );
        assert_eq!(
            fs::read(unfinished.join("whatsapp-1.db-wal")).expect("wal"),
            b"wal-bytes"
        );
        assert_eq!(
            fs::read(unfinished.join("whatsapp-export-2/page.html")).expect("page"),
            b"page-bytes"
        );
    }

    #[test]
    fn clear_leftovers_creates_nothing_when_folder_or_unfinished_is_absent() {
        let dir = tempdir().expect("temp folder");
        let missing = dir.path().join("does-not-exist");
        assert!(!clear_leftovers(&missing).expect("missing folder"));
        assert!(!missing.exists());

        fs::write(dir.path().join("moota.json"), b"{}").expect("moota json");
        let before = sorted_names(dir.path());
        assert!(!clear_leftovers(dir.path()).expect("no unfinished"));
        assert_eq!(sorted_names(dir.path()), before);
    }

    #[cfg(unix)]
    #[test]
    fn clear_leftovers_reports_plain_error_when_removal_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            }
        }
        let dir = tempdir().expect("temp folder");
        let unfinished = dir.path().join("Unfinished");
        fs::create_dir(&unfinished).expect("unfinished");
        fs::write(unfinished.join("whatsapp-1.db"), b"locked").expect("leftover");
        fs::set_permissions(&unfinished, fs::Permissions::from_mode(0o555))
            .expect("make unfinished read-only");
        let _restore = RestoreMode(unfinished.clone());

        let error = clear_leftovers(dir.path()).expect_err("read-only dir refuses removal");
        assert_eq!(error.to_string(), REMOVE_LEFTOVER_ERROR);
        assert!(!format!("{error:#}").contains("whatsapp-1.db"));
        assert!(unfinished.join("whatsapp-1.db").exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_unfinished_is_never_followed() {
        let dir = tempdir().expect("temp folder");
        let target = dir.path().join("other");
        fs::create_dir(&target).expect("target");
        fs::write(target.join("whatsapp-1.db"), b"keep").expect("target file");
        let unfinished = dir.path().join("Unfinished");
        std::os::unix::fs::symlink(&target, &unfinished).expect("symlink unfinished");

        assert!(!clear_leftovers(dir.path()).expect("skip symlink unfinished"));
        assert!(!dir.path().join("in-use.lock").exists());
        assert_eq!(
            fs::read(target.join("whatsapp-1.db")).expect("read"),
            b"keep"
        );

        let error = clear_leftovers_and_empty_dir(&unfinished).expect_err("refuse symlink");
        assert_eq!(error.to_string(), REMOVE_LEFTOVER_ERROR);
        assert_eq!(
            fs::read(target.join("whatsapp-1.db")).expect("read"),
            b"keep"
        );
    }
}
