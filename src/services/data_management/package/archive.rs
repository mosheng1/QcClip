use super::{Manifest, Result, Scope, invalid};
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use crypto_box::aead::{OsRng, rand_core::RngCore};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};
use zeroize::Zeroizing;

const MAGIC: &[u8] = b"QCCLIPPKG2\n";
const CHUNK: usize = 1024 * 1024;
const MAX_TOTAL: u64 = 64 * 1024 * 1024 * 1024;

pub(super) fn is_encrypted(path: &Path) -> Result<bool> {
    let mut file = File::open(path)?;
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    if header.starts_with(super::super::MAGIC) {
        return Ok(false);
    }
    if !header.starts_with(MAGIC) || header[11] > 1 {
        return invalid("无法识别数据包格式");
    }
    Ok(header[11] == 1)
}

fn key(password: &str, salt: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
    let mut key = Zeroizing::new([0; 32]);
    let params = Params::new(64 * 1024, 3, 1, Some(32))
        .map_err(|_| super::Error::Message("密码派生参数无效".into()))?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, key.as_mut())
        .map_err(|_| super::Error::Message("数据包密码处理失败".into()))?;
    Ok(key)
}

pub(super) fn write(
    job: &super::PackageJob,
    backup: bool,
    root: &Path,
    manifest: &Manifest,
    path: &Path,
    password: Option<&str>,
) -> Result<()> {
    let mut output = atomic_write_file::AtomicWriteFile::open(path)?;
    output.write_all(MAGIC)?;
    output.write_all(&[u8::from(password.is_some())])?;
    if let Some(password) = password {
        let mut salt = [0; 16];
        let mut prefix = [0; 16];
        OsRng.fill_bytes(&mut salt);
        OsRng.fill_bytes(&mut prefix);
        output.write_all(&salt)?;
        output.write_all(&prefix)?;
        let derived = key(password, &salt)?;
        let cipher = XChaCha20Poly1305::new_from_slice(derived.as_ref())
            .map_err(|_| super::Error::Message("数据包密钥无效".into()))?;
        let header = [MAGIC, &[1], &salt, &prefix].concat();
        let mut encrypted = EncryptWriter {
            output: &mut output,
            cipher,
            prefix,
            header,
            index: 0,
            buffer: Zeroizing::new(Vec::with_capacity(CHUNK)),
        };
        pack(job, backup, root, manifest, &mut encrypted)?;
        encrypted.flush()?;
        encrypted.block()?;
    } else {
        pack(job, backup, root, manifest, &mut output)?;
    }
    if backup {
        job.check()?;
    } else {
        job.commit()?;
    }
    output.as_file().sync_all()?;
    output.commit()?;
    Ok(())
}

fn pack(
    job: &super::PackageJob,
    backup: bool,
    root: &Path,
    manifest: &Manifest,
    writer: &mut dyn Write,
) -> Result<()> {
    let mut output = zstd::stream::write::Encoder::new(writer, 3)?;
    let json = serde_json::to_vec(manifest)?;
    output.write_all(&(json.len() as u32).to_le_bytes())?;
    output.write_all(&json)?;
    let files = super::super::managed_files(root)?;
    let files: Vec<_> = files
        .into_iter()
        .filter(|p| {
            !matches!(
                p.file_name().and_then(|n| n.to_str()),
                Some("qcclip.sqlite3-wal" | "qcclip.sqlite3-shm")
            )
        })
        .collect();
    if files.len() > 1_000_000 {
        return invalid("数据包文件数量过多");
    }
    output.write_all(&(files.len() as u32).to_le_bytes())?;
    let mut total = 0u64;
    let count = files.len() as u64;
    for (index, file) in files.into_iter().enumerate() {
        job.report(
            if backup {
                "package.backing_up"
            } else {
                "package.packing"
            },
            index as u64,
            count,
        )?;
        let name = file
            .strip_prefix(root)
            .map_err(|_| super::Error::Message("数据包文件路径无效".into()))?
            .to_string_lossy()
            .replace('\\', "/");
        let length = fs::metadata(&file)?.len();
        total = total
            .checked_add(length)
            .ok_or_else(|| super::Error::Message("数据包大小溢出".into()))?;
        if length > super::super::MAX_ENTRY_BYTES || total > MAX_TOTAL {
            return invalid("数据包超过支持的大小");
        }
        output.write_all(&(name.len() as u32).to_le_bytes())?;
        output.write_all(&length.to_le_bytes())?;
        // PKG2 在正文前保存物理文件哈希；小文件一次读取，大文件保持有界内存。
        if length <= CHUNK as u64 {
            use sha2::{Digest, Sha256};
            let mut bytes = vec![0; length as usize];
            File::open(&file)?.read_exact(&mut bytes)?;
            output.write_all(&Sha256::digest(&bytes))?;
            output.write_all(name.as_bytes())?;
            output.write_all(&bytes)?;
        } else {
            output.write_all(&super::super::hash_file(&file)?)?;
            output.write_all(name.as_bytes())?;
            if io::copy(&mut File::open(file)?, &mut output)? != length {
                return invalid("打包时资源大小发生变化");
            }
        }
    }
    output.finish()?;
    Ok(())
}

// 保持 PKG2 的分块边界；空块认证流结束，写入失败时不发布目标文件。
struct EncryptWriter<'a> {
    output: &'a mut dyn Write,
    cipher: XChaCha20Poly1305,
    prefix: [u8; 16],
    header: Vec<u8>,
    index: u64,
    buffer: Zeroizing<Vec<u8>>,
}
impl EncryptWriter<'_> {
    fn block(&mut self) -> io::Result<()> {
        let mut nonce = [0; 24];
        nonce[..16].copy_from_slice(&self.prefix);
        nonce[16..].copy_from_slice(&self.index.to_le_bytes());
        let aad = [
            self.header.as_slice(),
            &self.index.to_le_bytes(),
            &[u8::from(self.buffer.is_empty())],
        ]
        .concat();
        let encrypted = self
            .cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &self.buffer,
                    aad: &aad,
                },
            )
            .map_err(|_| io::Error::other("数据包加密失败"))?;
        self.output
            .write_all(&(encrypted.len() as u32).to_le_bytes())?;
        self.output.write_all(&encrypted)?;
        self.index += 1;
        self.buffer.clear();
        Ok(())
    }
}
impl Write for EncryptWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len().min(CHUNK - self.buffer.len());
        self.buffer.extend_from_slice(&bytes[..n]);
        if self.buffer.len() == CHUNK {
            self.block()?;
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        if !self.buffer.is_empty() {
            self.block()?;
        }
        self.output.flush()
    }
}

// 只在解码器需要更多输入时读取下一块；完整导入必须消费到已认证的结束块。
struct DecryptReader {
    file: File,
    cipher: XChaCha20Poly1305,
    header: Vec<u8>,
    prefix: [u8; 16],
    index: u64,
    bytes: Zeroizing<Vec<u8>>,
    pos: usize,
    done: bool,
}
impl Read for DecryptReader {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        if self.done || dst.is_empty() {
            return Ok(0);
        }
        if self.pos == self.bytes.len() {
            let mut size = [0; 4];
            self.file.read_exact(&mut size)?;
            let length = u32::from_le_bytes(size) as usize;
            if !(16..=CHUNK + 16).contains(&length) {
                return Err(io::Error::other("数据包加密分块无效"));
            }
            let mut encrypted = vec![0; length];
            self.file.read_exact(&mut encrypted)?;
            let last = length == 16;
            let mut nonce = [0; 24];
            nonce[..16].copy_from_slice(&self.prefix);
            nonce[16..].copy_from_slice(&self.index.to_le_bytes());
            let aad = [
                self.header.as_slice(),
                &self.index.to_le_bytes(),
                &[u8::from(last)],
            ]
            .concat();
            self.bytes = Zeroizing::new(
                self.cipher
                    .decrypt(
                        XNonce::from_slice(&nonce),
                        Payload {
                            msg: &encrypted,
                            aad: &aad,
                        },
                    )
                    .map_err(|_| io::Error::other("密码错误或数据包已损坏"))?,
            );
            self.index += 1;
            self.pos = 0;
            if last {
                if self.file.read(&mut [0])? != 0 {
                    return Err(io::Error::other("加密数据包包含多余内容"));
                }
                self.done = true;
                return Ok(0);
            }
        }
        let count = (&self.bytes[self.pos..]).read(dst)?;
        self.pos += count;
        Ok(count)
    }
}

struct Bounded {
    inner: Box<dyn Read>,
    remaining: u64,
}
impl Read for Bounded {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.remaining = self
            .remaining
            .checked_sub(n as u64)
            .ok_or_else(|| io::Error::other("数据包超过支持的大小"))?;
        Ok(n)
    }
}
fn decoder(path: &Path, password: Option<&str>) -> Result<Option<impl Read>> {
    let mut file = File::open(path)?;
    let mut magic = [0; 12];
    file.read_exact(&mut magic)?;
    if magic == super::super::MAGIC {
        return Ok(None);
    }
    if !magic.starts_with(MAGIC) {
        return invalid("无法识别数据包格式");
    }
    let stream: Box<dyn Read> = match magic[MAGIC.len()] {
        0 => Box::new(file),
        1 => {
            let password = password
                .filter(|p| !p.is_empty())
                .ok_or_else(|| super::Error::Message("请输入此数据包的密码".into()))?;
            let mut salt = [0; 16];
            let mut prefix = [0; 16];
            file.read_exact(&mut salt)?;
            file.read_exact(&mut prefix)?;
            let derived = key(password, &salt)?;
            let cipher = XChaCha20Poly1305::new_from_slice(derived.as_ref())
                .map_err(|_| super::Error::Message("数据包密钥无效".into()))?;
            Box::new(DecryptReader {
                file,
                cipher,
                header: [MAGIC, &[1], &salt, &prefix].concat(),
                prefix,
                index: 0,
                bytes: Zeroizing::new(Vec::new()),
                pos: 0,
                done: false,
            })
        }
        _ => return invalid("不支持的数据包加密方式"),
    };
    let limited = Bounded {
        inner: stream,
        remaining: MAX_TOTAL,
    };
    Ok(Some(zstd::stream::read::Decoder::new(limited)?))
}

fn manifest(mut input: impl Read) -> Result<Manifest> {
    let json_length = super::super::read_u32(&mut input)? as usize;
    if json_length > 1024 * 1024 {
        return invalid("数据包清单过大");
    }
    let mut json = vec![0; json_length];
    input.read_exact(&mut json)?;
    let manifest: Manifest = serde_json::from_slice(&json)?;
    if manifest.version != 2 || !manifest.scope.any() {
        return invalid("不支持的数据包版本或数据范围");
    }
    Ok(manifest)
}

pub(super) fn preview(path: &Path, password: Option<&str>) -> Result<Option<Manifest>> {
    decoder(path, password)?.map(manifest).transpose()
}

pub(super) fn read(
    job: &super::PackageJob,
    path: &Path,
    root: &Path,
    password: Option<&str>,
) -> Result<Manifest> {
    let Some(mut input) = decoder(path, password)? else {
        super::super::extract_archive(path, root)?;
        crate::services::database::Database::open(root.join("qcclip.sqlite3"))?;
        let mut manifest = super::snapshot::manifest(
            root,
            Scope {
                history: true,
                favorites: true,
                settings: root.join("config.json").is_file(),
                gallery: root.join("image_library").is_dir(),
            },
            false,
        )?;
        // 已发布的 DATA1 是包含迁移指纹的整库快照。
        manifest.full_backup = true;
        return Ok(manifest);
    };
    let manifest = manifest(&mut input)?;
    let count = super::super::read_u32(&mut input)?;
    if count > 1_000_000 {
        return invalid("数据包文件数量过多");
    }
    let mut paths = std::collections::HashSet::new();
    let mut total = 0u64;
    for index in 0..count {
        job.report("package.unpacking", index as u64, count as u64)?;
        let name_length = super::super::read_u32(&mut input)? as usize;
        let length = super::super::read_u64(&mut input)?;
        total = total
            .checked_add(length)
            .ok_or_else(|| super::Error::Message("数据包大小溢出".into()))?;
        if name_length == 0
            || name_length > 32768
            || length > super::super::MAX_ENTRY_BYTES
            || total > MAX_TOTAL
        {
            return invalid("数据包文件大小无效");
        }
        let mut hash = [0; 32];
        input.read_exact(&mut hash)?;
        let mut name = vec![0; name_length];
        input.read_exact(&mut name)?;
        let name = String::from_utf8(name)
            .map_err(|_| super::Error::Message("数据包路径编码无效".into()))?;
        if name.contains(['\\', '\0', ':'])
            || name.split('/').any(|part| {
                part.is_empty() || part == "." || part == ".." || part.ends_with(['.', ' '])
            })
            || !paths.insert(name.to_lowercase())
        {
            return invalid("数据包路径重复或无效");
        }
        let target = super::super::safe_join(root, &name)?;
        if !allowed(&name) {
            return invalid("数据包包含不支持的文件");
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        let actual = super::super::copy_file_contents(&mut input, &mut output, length)?;
        if actual != hash {
            return invalid("数据包文件校验失败");
        }
    }
    let mut extra = [0];
    if input.read(&mut extra)? != 0 {
        return invalid("数据包包含多余内容");
    }
    Ok(manifest)
}

fn allowed(name: &str) -> bool {
    name == "qcclip.sqlite3"
        || name == "config.json"
        || name == "state.json"
        || name.starts_with("data/")
        || name.starts_with("image_library/")
        || name.starts_with("sound/")
}
