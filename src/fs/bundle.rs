/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! IPA file format support, allowing it to be used as part of the guest
//! filesystem.
use crate::fs::{FsNode, GuestPath};
use crate::libc::time::{calendar_date_to_timestamp, tm};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Debug;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};
use zip::ZipArchive;

/// A helper struct to build an FsNode with files and directories coming in
/// arbitrary order. This is required, because ZIP files are allowed to store
/// entries in arbitrary order.
struct FsNodeBuilder {
    root: FsNode,
}

impl FsNodeBuilder {
    fn new() -> Self {
        Self {
            root: FsNode::dir(),
        }
    }

    fn find_or_make_directory(&mut self, path: &GuestPath) -> &mut FsNode {
        let mut current = &mut self.root;
        for part in path.as_str().split('/') {
            if part.is_empty() {
                continue;
            }
            assert_ne!(part, "..", "unexpected .. in path: {path:?}");
            let FsNode::Directory { children, .. } = current else {
                panic!("expected directory, got {current:?}");
            };

            let next = children.entry(part.to_string()).or_insert_with(FsNode::dir);
            current = next;
        }
        current
    }

    fn add_file(&mut self, path: &GuestPath, node: FsNode) {
        let (parent_name, file_name) = path.parent_and_file_name().unwrap();
        assert_ne!(file_name, "..", "unexpected .. in path: {path:?}");
        let dir = self.find_or_make_directory(parent_name);
        let FsNode::Directory { children, .. } = dir else {
            panic!("expected directory, got {dir:?}");
        };

        children.insert(file_name.to_string(), node);
    }

    fn add_directory(&mut self, path: &GuestPath) {
        self.find_or_make_directory(path);
    }

    fn build(self) -> FsNode {
        self.root
    }
}

/// Represents an open app bundle, either a directory or a zip file.
pub enum BundleData {
    HostDirectory(PathBuf),
    Zip {
        zip: ZipArchive<std::fs::File>,
        /// Path to the app bundle inside the zip file.
        /// It should be `"Payload/<app name>.app"` (no trailing slash!).
        bundle_path: String,
    },
}

/// Bounded timing data for opening an app package. This is diagnostic-only:
/// callers that do not need it continue to use [`BundleData::open_any`].
#[derive(Clone, Copy, Debug, Default)]
pub struct BundleOpenTimings {
    pub zip_open: Duration,
    pub archive_validation: Duration,
    pub bundle_discovery: Duration,
    pub archive_entries: usize,
}

impl BundleData {
    fn find_bundle_path_in_archive(zip: &mut ZipArchive<std::fs::File>) -> Result<String, String> {
        for i in 0..zip.len() {
            let file = zip
                .by_index(i)
                .map_err(|e| format!("Could not open IPA archive entry: {e}"))?;
            let path = file.name();
            if let Some(name) = path
                .strip_prefix("Payload/")
                .and_then(|path| path.split_once('/'))
                .and_then(|(name, _)| name.strip_suffix(".app"))
            {
                return Ok(format!("Payload/{name}.app"));
            }
        }
        Err("no app bundle found in the IPA archive".to_string())
    }

    pub fn bundle_name(&self) -> &str {
        match self {
            BundleData::HostDirectory(bundle_path) => {
                bundle_path.file_stem().unwrap().to_str().unwrap()
            }
            BundleData::Zip { bundle_path, .. } => bundle_path
                .rsplit_once('/')
                .unwrap()
                .1
                .strip_suffix(".app")
                .unwrap(),
        }
    }

    pub fn open_host_dir(path: &Path) -> Result<BundleData, String> {
        Ok(BundleData::HostDirectory(path.to_path_buf()))
    }

    pub fn open_ipa(path: &Path) -> Result<BundleData, String> {
        Self::open_ipa_timed(path).map(|(bundle, _)| bundle)
    }

    pub fn open_ipa_timed(path: &Path) -> Result<(BundleData, BundleOpenTimings), String> {
        let mut timings = BundleOpenTimings::default();
        let started = Instant::now();
        let file =
            std::fs::File::open(path).map_err(|e| format!("Could not open IPA file: {e}"))?;
        let mut zip =
            ZipArchive::new(file).map_err(|e| format!("Could not open IPA archive: {e}"))?;
        timings.zip_open = started.elapsed();
        timings.archive_entries = zip.len();
        // A damaged or incomplete file (e.g. an unfinished download) can have
        // entries that can't be read, so check them all here.
        let started = Instant::now();
        for i in 0..zip.len() {
            zip.by_index(i)
                .map_err(|e| format!("The IPA file is damaged or incomplete: {e}"))?;
        }
        timings.archive_validation = started.elapsed();
        let started = Instant::now();
        let bundle_path = Self::find_bundle_path_in_archive(&mut zip)?;
        timings.bundle_discovery = started.elapsed();
        Ok((BundleData::Zip { zip, bundle_path }, timings))
    }

    pub fn open_any(path: &Path) -> Result<BundleData, String> {
        Self::open_any_timed(path).map(|(bundle, _)| bundle)
    }

    pub fn open_any_timed(path: &Path) -> Result<(BundleData, BundleOpenTimings), String> {
        if path.is_file()
            && path
                .extension()
                .map(|ext| ext.eq_ignore_ascii_case("ipa"))
                .unwrap_or(false)
        {
            Self::open_ipa_timed(path)
        } else if path.is_dir() {
            Ok((Self::open_host_dir(path)?, BundleOpenTimings::default()))
        } else {
            Err(format!(
                "{} is not a directory or an IPA file",
                path.display()
            ))
        }
    }

    pub(super) fn into_fs_node(self) -> FsNode {
        match self {
            BundleData::HostDirectory(path) => FsNode::from_host_dir(&path, false),
            BundleData::Zip { zip, bundle_path } => {
                let archive = Rc::new(RefCell::new(zip));
                let archive_cache = Rc::new(RefCell::new(HashMap::new()));
                let metadata_map = Rc::new(RefCell::new(HashMap::new()));

                let mut archive_guard = (*archive).borrow_mut();

                let mut builder = FsNodeBuilder::new();
                for i in 0..archive_guard.len() {
                    let file = archive_guard.by_index(i).unwrap(); // TODO: report IO error?
                    let name = file.name();
                    if let Some(path) = name.strip_prefix(&bundle_path) {
                        let path = GuestPath::new(path);
                        if file.is_dir() {
                            builder.add_directory(path);
                        } else {
                            builder.add_file(
                                path,
                                FsNode::bundle_zip_file(IpaFileRef {
                                    archive: archive.clone(),
                                    archive_files_cache: archive_cache.clone(),
                                    metadata_map: metadata_map.clone(),
                                    index: i,
                                }),
                            );
                        }
                    }
                }
                builder.build()
            }
        }
    }

    pub fn read_plist(&mut self) -> Result<Vec<u8>, String> {
        match self {
            BundleData::HostDirectory(path) => {
                std::fs::read(path.join("Info.plist")).map_err(|e| {
                    format!("Could not read Info.plist from the app bundle directory: {e}")
                })
            }
            BundleData::Zip { zip, bundle_path } => {
                let mut file = zip
                    .by_name(&format!("{bundle_path}/Info.plist"))
                    .map_err(|e| format!("Could not open Info.plist from the IPA archive: {e}"))?;
                let mut buf = Vec::new();
                file.read_to_end(&mut buf)
                    .map_err(|e| format!("Could not read Info.plist from the IPA archive: {e}"))?;
                Ok(buf)
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ArchivedFileMetadata {
    /// Unix timestamp of file modification
    last_modified: i64,
    /// Uncompressed file size
    size: u64,
}

/// Shared (refcounted) copy of the decompressed version of a file in an IPA.
///
/// Seeking in compressed files is hard, so the simple solution is to read the
/// whole file into memory. This is shared so having multiple copies of the same
/// file open won't waste memory.
type DecompressedFile = Rc<[u8]>;

/// Represents a file inside an IPA bundle that can be opened.
#[derive(Debug)]
pub struct IpaFileRef {
    archive: Rc<RefCell<ZipArchive<std::fs::File>>>,
    archive_files_cache: Rc<RefCell<HashMap<usize, DecompressedFile>>>,
    metadata_map: Rc<RefCell<HashMap<usize, ArchivedFileMetadata>>>,
    index: usize,
}

impl IpaFileRef {
    pub fn open(&self) -> std::io::Result<IpaFile> {
        use std::collections::hash_map::Entry;
        let mut cache = self.archive_files_cache.borrow_mut();
        let bytes = match cache.entry(self.index) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let mut archive = self.archive.borrow_mut();
                let mut file = archive.by_index(self.index)?;
                let mut buf = Vec::new();
                // Do not publish partial bytes if decompression or CRC validation fails.
                file.read_to_end(&mut buf)?;
                #[cfg(windows)]
                crate::phase1::try_materials(&mut buf);
                entry.insert(Rc::from(buf))
            }
        };
        Ok(IpaFile {
            file: Cursor::new(Rc::clone(bytes)),
        })
    }

    // A stat request needs only the archive header, even for large resources.
    fn metadata(&self) -> Result<ArchivedFileMetadata, ()> {
        if let Some(metadata) = self.metadata_map.borrow().get(&self.index) {
            return Ok(*metadata);
        }
        let mut archive = self.archive.borrow_mut();
        let file = archive.by_index(self.index).map_err(|_| ())?;
        let modified = file.last_modified();
        let date = tm::from(
            modified.year(),
            modified.month(),
            modified.day(),
            modified.hour(),
            modified.minute(),
            modified.second(),
        );
        let metadata = ArchivedFileMetadata {
            last_modified: calendar_date_to_timestamp(date).into(),
            size: file.size(),
        };
        self.metadata_map.borrow_mut().insert(self.index, metadata);
        Ok(metadata)
    }

    pub fn get_last_modified(&self) -> Result<i64, ()> {
        Ok(self.metadata()?.last_modified)
    }

    pub fn get_size(&self) -> Result<u64, ()> {
        Ok(self.metadata()?.size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::{write::FileOptions, CompressionMethod, ZipWriter};

    #[test]
    fn damaged_entry_never_enters_cache_or_blocks_neighbors() {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = FileOptions::default().compression_method(CompressionMethod::Stored);
        writer.start_file("broken", options).unwrap();
        writer.write_all(b"bad-check").unwrap();
        writer.start_file("neighbor", options).unwrap();
        writer.write_all(b"good").unwrap();
        let mut bytes = writer.finish().unwrap().into_inner();
        let offset = bytes.windows(9).position(|w| w == b"bad-check").unwrap();
        bytes[offset] ^= 1;
        let path = std::env::temp_dir().join(format!("idared-crc-{}.zip", std::process::id()));
        let mut output = std::fs::File::create_new(&path).unwrap();
        output.write_all(&bytes).unwrap();
        drop(output);
        {
            let archive = ZipArchive::new(std::fs::File::open(&path).unwrap()).unwrap();
            let mut member = IpaFileRef {
                archive: Rc::new(RefCell::new(archive)),
                archive_files_cache: Default::default(),
                metadata_map: Default::default(),
                index: 0,
            };
            assert_eq!(member.get_size(), Ok(9));
            assert!(member.get_last_modified().is_ok());
            assert!(member.archive_files_cache.borrow().is_empty());
            for _ in 0..2 {
                assert!(member.open().is_err());
                assert!(member.archive_files_cache.borrow().is_empty());
            }
            member.index = 1;
            assert_eq!(&**member.open().unwrap().file.get_ref(), b"good");
            assert_eq!(member.archive_files_cache.borrow().len(), 1);
        }
        std::fs::remove_file(path).unwrap();
    }
}

/// Represents an opened file in an IPA bundle.
pub struct IpaFile {
    file: Cursor<DecompressedFile>,
}

impl Debug for IpaFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IpaFile")
            .field("size", &self.file.get_ref().len())
            .finish()
    }
}

impl Read for IpaFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.file.read(buf)
    }
}

impl std::io::Seek for IpaFile {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.file.seek(pos)
    }
}
