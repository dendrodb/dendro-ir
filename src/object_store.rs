//! Object storage adapter (H49): client contract, ObjectDisk, multipart,
//! manifest pointer, read cache and retrying wrapper.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::disk::{Disk, FileId, IoError};
use crate::fault::RetryPolicy;
use crate::plan_key::fnv1a64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutCondition {
    Any,
    Absent,
    Etag(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectMeta {
    pub key: String,
    pub etag: u64,
    pub size: u64,
}

pub trait ObjectClient {
    fn put(&mut self, key: &str, bytes: &[u8]) -> Result<u64, IoError>;
    fn get(&self, key: &str) -> Result<Vec<u8>, IoError>;
    fn delete(&mut self, key: &str) -> Result<(), IoError>;
    fn list(&self, prefix: &str) -> Result<Vec<String>, IoError>;
    fn head(&self, key: &str) -> Option<ObjectMeta>;

    fn put_conditional(
        &mut self,
        _key: &str,
        _bytes: &[u8],
        _condition: PutCondition,
    ) -> Result<u64, IoError> {
        Err(IoError::Disk("conditional put unsupported".to_string()))
    }

    fn begin_multipart(&mut self, _key: &str) -> Result<String, IoError> {
        Err(IoError::Disk("multipart unsupported".to_string()))
    }

    fn upload_part(&mut self, _upload: &str, _part: u32, _bytes: &[u8]) -> Result<u64, IoError> {
        Err(IoError::Disk("multipart unsupported".to_string()))
    }

    fn complete_multipart(&mut self, _upload: &str) -> Result<u64, IoError> {
        Err(IoError::Disk("multipart unsupported".to_string()))
    }

    fn abort_multipart(&mut self, _upload: &str) -> Result<(), IoError> {
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
struct Upload {
    key: String,
    parts: BTreeMap<u32, Vec<u8>>,
}

#[derive(Clone, Debug, Default)]
pub struct MemoryObjectClient {
    objects: BTreeMap<String, Vec<u8>>,
    etags: BTreeMap<String, u64>,
    uploads: BTreeMap<String, Upload>,
    next_upload: u64,
    fail_next: usize,
    corrupt_etag: bool,
}

impl MemoryObjectClient {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fail_next(&mut self, count: usize) {
        self.fail_next = count;
    }

    pub fn corrupt_next_etag(&mut self) {
        self.corrupt_etag = true;
    }

    fn maybe_fail(&mut self) -> Result<(), IoError> {
        if self.fail_next > 0 {
            self.fail_next -= 1;
            return Err(IoError::Disk("transient object failure".to_string()));
        }
        Ok(())
    }
}

impl ObjectClient for MemoryObjectClient {
    fn put(&mut self, key: &str, bytes: &[u8]) -> Result<u64, IoError> {
        self.maybe_fail()?;
        let etag = fnv1a64(bytes);
        self.objects.insert(key.to_string(), bytes.to_vec());
        self.etags.insert(key.to_string(), etag);
        Ok(etag)
    }

    fn get(&self, key: &str) -> Result<Vec<u8>, IoError> {
        self.objects
            .get(key)
            .cloned()
            .ok_or(IoError::NotFound(FileId(0)))
    }

    fn delete(&mut self, key: &str) -> Result<(), IoError> {
        self.objects.remove(key);
        self.etags.remove(key);
        Ok(())
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, IoError> {
        Ok(self
            .objects
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect())
    }

    fn head(&self, key: &str) -> Option<ObjectMeta> {
        let bytes = self.objects.get(key)?;
        let mut etag = *self.etags.get(key)?;
        if self.corrupt_etag {
            etag ^= 0xFFFF;
        }
        Some(ObjectMeta {
            key: key.to_string(),
            etag,
            size: bytes.len() as u64,
        })
    }

    fn put_conditional(
        &mut self,
        key: &str,
        bytes: &[u8],
        condition: PutCondition,
    ) -> Result<u64, IoError> {
        let current = self.head(key).map(|meta| meta.etag);
        let matches = match condition {
            PutCondition::Any => true,
            PutCondition::Absent => current.is_none(),
            PutCondition::Etag(etag) => current == Some(etag),
        };
        if !matches {
            return Err(IoError::Disk("conditional put failed".to_string()));
        }
        self.put(key, bytes)
    }

    fn begin_multipart(&mut self, key: &str) -> Result<String, IoError> {
        self.next_upload += 1;
        let id = format!("upload-{}", self.next_upload);
        self.uploads.insert(
            id.clone(),
            Upload {
                key: key.to_string(),
                parts: BTreeMap::new(),
            },
        );
        Ok(id)
    }

    fn upload_part(&mut self, upload: &str, part: u32, bytes: &[u8]) -> Result<u64, IoError> {
        self.maybe_fail()?;
        let entry = self
            .uploads
            .get_mut(upload)
            .ok_or(IoError::Disk("unknown upload".to_string()))?;
        entry.parts.insert(part, bytes.to_vec());
        Ok(fnv1a64(bytes))
    }

    fn complete_multipart(&mut self, upload: &str) -> Result<u64, IoError> {
        let entry = self
            .uploads
            .remove(upload)
            .ok_or(IoError::Disk("unknown upload".to_string()))?;
        if entry.parts.is_empty() {
            return Err(IoError::Disk("no parts".to_string()));
        }
        let mut data = Vec::new();
        for expected in 1..=entry.parts.len() as u32 {
            let part = entry
                .parts
                .get(&expected)
                .ok_or(IoError::Disk(format!("missing part {expected}")))?;
            data.extend(part);
        }
        self.put(&entry.key, &data)
    }

    fn abort_multipart(&mut self, upload: &str) -> Result<(), IoError> {
        self.uploads.remove(upload);
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct LocalObjectClient {
    root: PathBuf,
}

impl LocalObjectClient {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, IoError> {
        fs::create_dir_all(root.as_ref()).map_err(|error| IoError::Disk(error.to_string()))?;
        Ok(Self {
            root: root.as_ref().to_path_buf(),
        })
    }

    fn path(&self, key: &str) -> PathBuf {
        self.root.join(key.trim_start_matches('/'))
    }

    fn read_dir(&self, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                self.read_dir(&path, out);
            } else if let Ok(relative) = path.strip_prefix(&self.root) {
                // 对象 key 一律用 `/` 分隔，避免 Windows 下返回 `\` 造成前缀匹配失败。
                out.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

impl ObjectClient for LocalObjectClient {
    fn put(&mut self, key: &str, bytes: &[u8]) -> Result<u64, IoError> {
        let path = self.path(key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| IoError::Disk(error.to_string()))?;
        }
        let temp = path.with_extension("tmp");
        fs::write(&temp, bytes).map_err(|error| IoError::Disk(error.to_string()))?;
        fs::rename(&temp, &path).map_err(|error| IoError::Disk(error.to_string()))?;
        Ok(fnv1a64(bytes))
    }

    fn get(&self, key: &str) -> Result<Vec<u8>, IoError> {
        fs::read(self.path(key)).map_err(|_| IoError::NotFound(FileId(0)))
    }

    fn delete(&mut self, key: &str) -> Result<(), IoError> {
        fs::remove_file(self.path(key)).map_err(|_| IoError::NotFound(FileId(0)))
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, IoError> {
        let mut keys = Vec::new();
        self.read_dir(&self.root, &mut keys);
        Ok(keys
            .into_iter()
            .filter(|key| key.starts_with(prefix))
            .collect())
    }

    fn head(&self, key: &str) -> Option<ObjectMeta> {
        let bytes = fs::read(self.path(key)).ok()?;
        Some(ObjectMeta {
            key: key.to_string(),
            etag: fnv1a64(&bytes),
            size: bytes.len() as u64,
        })
    }

    fn put_conditional(
        &mut self,
        key: &str,
        bytes: &[u8],
        condition: PutCondition,
    ) -> Result<u64, IoError> {
        let current = self.head(key).map(|meta| meta.etag);
        let matches = match condition {
            PutCondition::Any => true,
            PutCondition::Absent => current.is_none(),
            PutCondition::Etag(etag) => current == Some(etag),
        };
        if !matches {
            return Err(IoError::Disk("conditional put failed".to_string()));
        }
        self.put(key, bytes)
    }
}

#[derive(Clone, Debug)]
pub struct ObjectDisk<C: ObjectClient> {
    client: C,
    prefix: String,
}

impl<C: ObjectClient> ObjectDisk<C> {
    pub fn new(client: C, prefix: impl Into<String>) -> Self {
        Self {
            client,
            prefix: prefix.into(),
        }
    }

    pub fn client(&self) -> &C {
        &self.client
    }

    pub fn client_mut(&mut self) -> &mut C {
        &mut self.client
    }

    pub fn key(&self, file: FileId) -> String {
        format!("{}/file-{}", self.prefix, file.0)
    }

    /// Multipart write for large objects; parts are addressed from 1.
    pub fn put_large(&mut self, key: &str, bytes: &[u8], part_size: usize) -> Result<u64, IoError> {
        let upload = self.client.begin_multipart(key)?;
        let size = part_size.max(1);
        for (part, chunk) in (1u32..).zip(bytes.chunks(size)) {
            if let Err(error) = self.client.upload_part(&upload, part, chunk) {
                let _ = self.client.abort_multipart(&upload);
                return Err(error);
            }
        }
        self.client.complete_multipart(&upload)
    }
}

impl<C: ObjectClient> Disk for ObjectDisk<C> {
    fn append(&mut self, file: FileId, bytes: &[u8]) -> Result<(), IoError> {
        let key = self.key(file);
        let mut data = self.client.get(&key).unwrap_or_default();
        data.extend_from_slice(bytes);
        self.client.put(&key, &data).map(|_| ())
    }

    fn sync(&mut self, file: FileId) -> Result<(), IoError> {
        if self.client.head(&self.key(file)).is_some() {
            Ok(())
        } else {
            Err(IoError::NotFound(file))
        }
    }

    fn read(&self, file: FileId) -> Result<Vec<u8>, IoError> {
        let key = self.key(file);
        let bytes = self.client.get(&key)?;
        if let Some(meta) = self.client.head(&key) {
            if meta.etag != fnv1a64(&bytes) {
                return Err(IoError::Disk("object checksum mismatch".to_string()));
            }
        }
        Ok(bytes)
    }

    fn write_atomic(&mut self, file: FileId, bytes: &[u8]) -> Result<(), IoError> {
        self.client.put(&self.key(file), bytes).map(|_| ())
    }

    fn remove(&mut self, file: FileId) -> Result<(), IoError> {
        self.client.delete(&self.key(file))
    }
}

#[derive(Clone, Debug)]
pub struct SegmentedWal<C: ObjectClient> {
    client: C,
    prefix: String,
    segment_size: usize,
    segment: u64,
    buffer: Vec<u8>,
    flushed: Vec<String>,
}

impl<C: ObjectClient> SegmentedWal<C> {
    pub fn new(client: C, prefix: impl Into<String>, segment_size: usize) -> Self {
        Self {
            client,
            prefix: prefix.into(),
            segment_size: segment_size.max(1),
            segment: 0,
            buffer: Vec::new(),
            flushed: Vec::new(),
        }
    }

    pub fn append(&mut self, bytes: &[u8]) -> Result<(), IoError> {
        if !self.buffer.is_empty() && self.buffer.len() + bytes.len() > self.segment_size {
            self.flush()?;
        }
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() >= self.segment_size {
            self.flush()?;
        }
        Ok(())
    }

    pub fn flush(&mut self) -> Result<Option<String>, IoError> {
        if self.buffer.is_empty() {
            return Ok(None);
        }
        let key = format!("{}/wal/{:08}", self.prefix, self.segment);
        self.client.put(&key, &self.buffer)?;
        self.segment += 1;
        self.flushed.push(key.clone());
        self.buffer.clear();
        Ok(Some(key))
    }

    pub fn read_all(&self) -> Result<Vec<u8>, IoError> {
        let mut keys = self.client.list(&format!("{}/wal/", self.prefix))?;
        keys.sort();
        let mut data = Vec::new();
        for key in keys {
            data.extend(self.client.get(&key)?);
        }
        Ok(data)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestPointer {
    pub generation: u64,
    pub key: String,
}

impl ManifestPointer {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(self.generation.to_le_bytes());
        out.extend((self.key.len() as u32).to_le_bytes());
        out.extend(self.key.as_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 12 {
            return None;
        }
        let generation = u64::from_le_bytes(bytes[..8].try_into().ok()?);
        let len = u32::from_le_bytes(bytes[8..12].try_into().ok()?) as usize;
        if bytes.len() != 12 + len {
            return None;
        }
        Some(Self {
            generation,
            key: String::from_utf8(bytes[12..].to_vec()).ok()?,
        })
    }
}

pub struct ObjectManifest<C: ObjectClient> {
    client: C,
    prefix: String,
    current: Option<ManifestPointer>,
}

impl<C: ObjectClient> ObjectManifest<C> {
    pub fn new(client: C, prefix: impl Into<String>) -> Self {
        Self {
            client,
            prefix: prefix.into(),
            current: None,
        }
    }

    pub fn client(&self) -> &C {
        &self.client
    }

    pub fn client_mut(&mut self) -> &mut C {
        &mut self.client
    }

    fn pointer_key(&self) -> String {
        format!("{}/manifest/POINTER", self.prefix)
    }

    fn manifest_key(&self, generation: u64) -> String {
        format!("{}/manifest/{}", self.prefix, generation)
    }

    pub fn write(&mut self, bytes: &[u8]) -> Result<u64, IoError> {
        let generation = self.current.as_ref().map_or(1, |pointer| pointer.generation + 1);
        let key = self.manifest_key(generation);
        self.client.put(&key, bytes)?;
        let pointer = ManifestPointer {
            generation,
            key,
        };
        let pointer_key = self.pointer_key();
        let current = self.client.head(&pointer_key).map(|meta| meta.etag);
        let condition = current.map_or(PutCondition::Absent, PutCondition::Etag);
        self.client
            .put_conditional(&pointer_key, &pointer.encode(), condition)?;
        self.current = Some(pointer);
        Ok(generation)
    }

    pub fn read(&mut self) -> Result<Option<Vec<u8>>, IoError> {
        let pointer = self
            .client
            .get(&self.pointer_key())
            .ok()
            .and_then(|bytes| ManifestPointer::decode(&bytes));
        let Some(pointer) = pointer else {
            return Ok(None);
        };
        let mut generation = pointer.generation;
        while generation > 0 {
            let key = self.manifest_key(generation);
            if let Ok(bytes) = self.client.get(&key) {
                if let Some(meta) = self.client.head(&key) {
                    if meta.etag == fnv1a64(&bytes) {
                        self.current = Some(ManifestPointer {
                            generation,
                            key,
                        });
                        return Ok(Some(bytes));
                    }
                }
            }
            generation -= 1;
        }
        Ok(None)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ReadCache {
    capacity: usize,
    entries: BTreeMap<String, (Vec<u8>, u64)>,
    tick: u64,
}

impl ReadCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: BTreeMap::new(),
            tick: 0,
        }
    }

    pub fn get(&mut self, key: &str) -> Option<Vec<u8>> {
        self.tick += 1;
        let (bytes, used) = self.entries.get_mut(key)?;
        *used = self.tick;
        Some(bytes.clone())
    }

    pub fn put(&mut self, key: impl Into<String>, bytes: Vec<u8>) {
        self.tick += 1;
        if self.entries.len() >= self.capacity {
            if let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| key.clone())
            {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(key.into(), (bytes, self.tick));
    }

    pub fn invalidate(&mut self, key: &str) {
        self.entries.remove(key);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

pub struct RetryingObjectClient<C: ObjectClient> {
    inner: C,
    policy: RetryPolicy,
}

impl<C: ObjectClient> RetryingObjectClient<C> {
    pub fn new(inner: C, policy: RetryPolicy) -> Self {
        Self { inner, policy }
    }

    fn retry<T>(&mut self, mut op: impl FnMut(&mut C) -> Result<T, IoError>) -> Result<T, IoError> {
        let mut last = IoError::Disk("object operation failed".to_string());
        for _ in 0..self.policy.max_attempts {
            match op(&mut self.inner) {
                Ok(value) => return Ok(value),
                Err(error) => last = error,
            }
        }
        Err(last)
    }
}

impl<C: ObjectClient> ObjectClient for RetryingObjectClient<C> {
    fn put(&mut self, key: &str, bytes: &[u8]) -> Result<u64, IoError> {
        let key = key.to_string();
        let bytes = bytes.to_vec();
        self.retry(|inner| inner.put(&key, &bytes))
    }

    fn get(&self, key: &str) -> Result<Vec<u8>, IoError> {
        self.inner.get(key)
    }

    fn delete(&mut self, key: &str) -> Result<(), IoError> {
        let key = key.to_string();
        self.retry(|inner| inner.delete(&key))
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, IoError> {
        self.inner.list(prefix)
    }

    fn head(&self, key: &str) -> Option<ObjectMeta> {
        self.inner.head(key)
    }
}
