use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;

use dx_base::util::error::impl_error;

use crate::block::BlockError;
use crate::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsError {
    NotFound,
    NotADirectory,
    IsADirectory,
    AlreadyExists,
    NotEmpty,
    ReadOnly,
    InvalidPath,
    Busy,
    NoSpace,
    Corrupt,
    Dirty,
    CrossDevice,
    Device(BlockError),
}

impl_error!(FsError {
    Self::NotFound => "not found",
    Self::NotADirectory => "not a directory",
    Self::IsADirectory => "is a directory",
    Self::AlreadyExists => "already exists",
    Self::NotEmpty => "directory is not empty",
    Self::ReadOnly => "read-only",
    Self::InvalidPath => "invalid path",
    Self::Busy => "in use",
    Self::NoSpace => "no space left",
    Self::Corrupt => "filesystem is damaged",
    Self::Dirty => "not cleanly unmounted; check it first",
    Self::CrossDevice => "cannot move between filesystems",
    Self::Device(_) => "device error",
});

impl From<BlockError> for FsError {
    fn from(error: BlockError) -> Self {
        FsError::Device(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    File,
    Directory,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub kind: NodeKind,
    /// Bytes in a file; zero for a directory.
    pub len: u64,
}

/// A file or directory.
///
/// Only hands out one live node per file, hence wrapped in a [`Arc<Node>`]
pub trait Node: Any + Send + Sync {
    fn kind(&self) -> NodeKind;

    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lookup(&self, name: &str) -> Result<Arc<dyn Node>, FsError>;

    fn entries(&self) -> Result<Vec<DirEntry>, FsError>;

    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> Result<usize, FsError>;

    fn write_at(&self, _offset: u64, _data: &[u8]) -> Result<usize, FsError> {
        Err(FsError::ReadOnly)
    }

    fn truncate(&self, _length: u64) -> Result<(), FsError> {
        Err(FsError::ReadOnly)
    }

    fn create(&self, _name: &str, _kind: NodeKind) -> Result<Arc<dyn Node>, FsError> {
        Err(FsError::ReadOnly)
    }

    fn remove(&self, _name: &str) -> Result<(), FsError> {
        Err(FsError::ReadOnly)
    }

    /// Moves the child `name` to `new_name` in `target`, a directory of the
    /// same filesystem, which may be this one. An existing name is not
    /// replaced. The caller keeps a directory from moving into itself.
    fn rename(&self, _name: &str, _target: &dyn Node, _new_name: &str) -> Result<(), FsError> {
        Err(FsError::ReadOnly)
    }
}

/// A mounted filesystem.
pub trait FileSystem: Send + Sync {
    fn root(&self) -> Arc<dyn Node>;

    /// Returns once every change is on stable storage.
    fn sync(&self) -> Result<(), FsError> {
        Ok(())
    }

    /// Syncs and leaves the storage as cleanly shut down
    fn unmount(&self) -> Result<(), FsError> {
        self.sync()
    }

    fn is_writable(&self) -> bool {
        true
    }
}

struct Mount {
    id: u32,
    /// The mount holding the directory this one covers; `None` for `/`.
    parent: Option<u32>,
    /// The covered directory, matched by identity. `None` for `/`.
    covered: Option<Arc<dyn Node>>,
    /// The directories on the way to the mount point, and the mount point
    above: Vec<Arc<dyn Node>>,
    root: Arc<dyn Node>,
    filesystem: Arc<dyn FileSystem>,
    path: String,
    source: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountInfo {
    pub path: String,
    /// What the caller said was mounted.
    pub source: String,
    pub writable: bool,
}

/// A node, and the mount it was reached through.
#[derive(Clone)]
struct Place {
    node: Arc<dyn Node>,
    mount: u32,
}

struct Table {
    mounts: Vec<Mount>,
    next_id: u32,
}

impl Table {
    fn covering(&self, node: &Arc<dyn Node>) -> Option<&Mount> {
        self.mounts.iter().find(|mount| mount.covered.as_ref().is_some_and(|covered| same(covered, node)))
    }
}

fn same(a: &Arc<dyn Node>, b: &Arc<dyn Node>) -> bool {
    core::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

pub struct Vfs {
    table: Mutex<Table>,
    /// Held while the set of mount points may change, or while removing
    /// something that could be one.
    changes: Mutex<()>,
}

impl Default for Vfs {
    fn default() -> Self {
        Self::new()
    }
}

impl Vfs {
    pub const fn new() -> Vfs {
        Vfs { table: Mutex::new(Table { mounts: Vec::new(), next_id: 0 }), changes: Mutex::new(()) }
    }

    /// Mounts `filesystem` on an existing directory. `/` must be mounted first.
    /// `source` names it in [`mounts`](Self::mounts).
    ///
    /// The caller must not mount one volume twice.
    pub fn mount(&self, path: &str, source: &str, filesystem: Arc<dyn FileSystem>) -> Result<(), FsError> {
        let _changes = self.changes.lock();
        let (parent, covered, above) = if self.table.lock().mounts.is_empty() {
            if path != "/" {
                return Err(FsError::NotFound);
            }
            (None, None, Vec::new())
        } else {
            let mut places = self.places(path)?;
            let above = places.iter().map(|place| place.node.clone()).collect();
            let target = places.pop().ok_or(FsError::NotFound)?;
            if target.node.kind() != NodeKind::Directory {
                return Err(FsError::NotADirectory);
            }
            if self.table.lock().mounts.iter().any(|mount| same(&mount.root, &target.node)) {
                return Err(FsError::Busy);
            }
            (Some(target.mount), Some(target.node), above)
        };
        let root = filesystem.root();
        let mut table = self.table.lock();
        let id = table.next_id;
        table.next_id += 1;
        table.mounts.push(Mount { id, parent, covered, above, root, filesystem, path: path.into(), source: source.into() });
        Ok(())
    }

    /// Removes the filesystem mounted at `path`. Refused while
    /// another is mounted below it. Nodes already open stay usable.
    pub fn unmount(&self, path: &str) -> Result<(), FsError> {
        let _changes = self.changes.lock();
        let target = self.walk(path)?;
        let filesystem = {
            let table = self.table.lock();
            let mount = table.mounts.iter().find(|mount| same(&mount.root, &target.node)).ok_or(FsError::NotFound)?;
            if table.mounts.iter().any(|other| other.parent == Some(mount.id)) {
                return Err(FsError::Busy);
            }
            mount.filesystem.clone()
        };
        filesystem.unmount()?;
        self.table.lock().mounts.retain(|mount| mount.id != target.mount);
        Ok(())
    }

    pub fn mounts(&self) -> Vec<MountInfo> {
        let table = self.table.lock();
        let info = |mount: &Mount| MountInfo {
            path: mount.path.clone(),
            source: mount.source.clone(),
            writable: mount.filesystem.is_writable(),
        };
        table.mounts.iter().map(info).collect()
    }
    
    pub fn open(&self, path: &str) -> Result<Arc<dyn Node>, FsError> {
        Ok(self.walk(path)?.node)
    }

    pub fn create(&self, path: &str, kind: NodeKind) -> Result<Arc<dyn Node>, FsError> {
        let (parent, name) = split(path)?;
        self.walk(parent)?.node.create(name, kind)
    }

    pub fn remove(&self, path: &str) -> Result<(), FsError> {
        let (parent, name) = split(path)?;
        let _changes = self.changes.lock();
        let parent = self.walk(parent)?.node;
        let child = parent.lookup(name)?;
        if self.table.lock().covering(&child).is_some() {
            return Err(FsError::Busy);
        }
        parent.remove(name)
    }

    /// Renames or moves `from` to `to`, both absolute. Refused between
    /// filesystems, and for mount points and the directories above them.
    pub fn rename(&self, from: &str, to: &str) -> Result<(), FsError> {
        let (from_parent, from_name) = split(from)?;
        let (to_parent, to_name) = split(to)?;
        let _changes = self.changes.lock();
        let source_parent = self.walk(from_parent)?;
        let source = source_parent.node.lookup(from_name)?;
        {
            let table = self.table.lock();
            let holds_mount = table.mounts.iter().any(|mount| mount.above.iter().any(|node| same(node, &source)));
            if holds_mount || table.covering(&source).is_some() {
                return Err(FsError::Busy);
            }
        }
        let target = self.places(to_parent)?;
        if target.iter().any(|place| same(&place.node, &source)) {
            return Err(FsError::InvalidPath);
        }
        let target = target.last().ok_or(FsError::NotFound)?;
        if target.mount != source_parent.mount {
            return Err(FsError::CrossDevice);
        }
        source_parent.node.rename(from_name, &*target.node, to_name)
    }

    /// Unmounts every filesystem for shutdown. The tree stays readable
    pub fn shut_down(&self) -> Result<(), FsError> {
        let _changes = self.changes.lock();
        let filesystems: Vec<_> = self.table.lock().mounts.iter().rev().map(|mount| mount.filesystem.clone()).collect();
        filesystems.iter().fold(Ok(()), |result, filesystem| result.and(filesystem.unmount()))
    }

    fn walk(&self, path: &str) -> Result<Place, FsError> {
        self.places(path)?.pop().ok_or(FsError::NotFound)
    }

    /// Follows a path, returning every place from the root to its end.
    fn places(&self, path: &str) -> Result<Vec<Place>, FsError> {
        let rest = path.strip_prefix('/').ok_or(FsError::InvalidPath)?;
        let root = {
            let table = self.table.lock();
            let mount = table.mounts.iter().find(|mount| mount.covered.is_none()).ok_or(FsError::NotFound)?;
            Place { node: mount.root.clone(), mount: mount.id }
        };
        // The places from the root down, so `..` needs no help from filesystems.
        let mut places = Vec::new();
        places.push(root);
        if rest.is_empty() {
            return Ok(places);
        }
        for part in rest.split('/') {
            let current = places[places.len() - 1].clone();
            if current.node.kind() != NodeKind::Directory {
                return Err(FsError::NotADirectory);
            }
            match part {
                "" | "." => {}
                ".." => {
                    if places.len() > 1 {
                        places.pop();
                    }
                }
                name => {
                    // The lookup may read the disk, so the table is not locked.
                    let child = current.node.lookup(name)?;
                    let place = match self.table.lock().covering(&child) {
                        Some(mount) => Place { node: mount.root.clone(), mount: mount.id },
                        None => Place { node: child, mount: current.mount },
                    };
                    places.push(place);
                }
            }
        }
        Ok(places)
    }
}

/// Writes an absolute path without `.`, `..` or repeated slashes. This is by
/// the text alone, so check that the path opens first.
pub fn normalize(path: &str) -> String {
    let mut names = Vec::new();
    for name in path.split('/') {
        match name {
            "" | "." => {}
            ".." => {
                names.pop();
            }
            name => names.push(name),
        }
    }
    let mut normal = String::from("/");
    normal.push_str(&names.join("/"));
    normal
}

/// Splits a path into its parent and last name, for operations that change
/// the parent.
fn split(path: &str) -> Result<(&str, &str), FsError> {
    let trimmed = path.trim_end_matches('/');
    let at = trimmed.rfind('/').ok_or(FsError::InvalidPath)?;
    let name = &trimmed[at + 1..];
    if !path.starts_with('/') || matches!(name, "" | "." | "..") {
        return Err(FsError::InvalidPath);
    }
    Ok((if at == 0 { "/" } else { &trimmed[..at] }, name))
}
