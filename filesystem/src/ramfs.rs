use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;

use crate::sync::Mutex;
use crate::vfs::{DirEntry, FileSystem, FsError, Node, NodeKind};

pub struct RamFs {
    root: Arc<RamNode>,
}

impl Default for RamFs {
    fn default() -> Self {
        Self::new()
    }
}

impl RamFs {
    pub fn new() -> RamFs {
        RamFs { root: Arc::new(RamNode::new(NodeKind::Directory)) }
    }
}

impl FileSystem for RamFs {
    fn root(&self) -> Arc<dyn Node> {
        self.root.clone()
    }
}

enum RamNode {
    File(Mutex<Vec<u8>>),
    /// `None` once removed, so that nothing is created in a detached directory.
    Directory(Mutex<Option<BTreeMap<String, Arc<RamNode>>>>),
}

impl RamNode {
    fn new(kind: NodeKind) -> RamNode {
        match kind {
            NodeKind::File => RamNode::File(Mutex::new(Vec::new())),
            NodeKind::Directory => RamNode::Directory(Mutex::new(Some(BTreeMap::new()))),
        }
    }
}

/// Grows or shrinks `data`, reporting a failed allocation.
fn resize(data: &mut Vec<u8>, length: usize) -> Result<(), FsError> {
    data.try_reserve(length.saturating_sub(data.len())).map_err(|_| FsError::NoSpace)?;
    data.resize(length, 0);
    Ok(())
}

impl RamNode {
    /// Puts `node` in this directory under a name that is not in use.
    fn insert(&self, name: &str, node: Arc<RamNode>) -> Result<(), FsError> {
        let RamNode::Directory(children) = self else { return Err(FsError::NotADirectory) };
        let mut children = children.lock();
        let children = children.as_mut().ok_or(FsError::NotFound)?;
        if children.contains_key(name) {
            return Err(FsError::AlreadyExists);
        }
        children.insert(name.into(), node);
        Ok(())
    }
}

impl Node for RamNode {
    fn kind(&self) -> NodeKind {
        match self {
            RamNode::File(_) => NodeKind::File,
            RamNode::Directory(_) => NodeKind::Directory,
        }
    }

    fn len(&self) -> u64 {
        match self {
            RamNode::File(data) => data.lock().len() as u64,
            RamNode::Directory(_) => 0,
        }
    }

    fn lookup(&self, name: &str) -> Result<Arc<dyn Node>, FsError> {
        let RamNode::Directory(children) = self else { return Err(FsError::NotADirectory) };
        let child = children.lock().as_ref().and_then(|children| children.get(name).cloned());
        Ok(child.ok_or(FsError::NotFound)?)
    }

    fn entries(&self) -> Result<Vec<DirEntry>, FsError> {
        let RamNode::Directory(children) = self else { return Err(FsError::NotADirectory) };
        let children = children.lock();
        let entries = children.iter().flatten();
        Ok(entries.map(|(name, node)| DirEntry { name: name.clone(), kind: node.kind(), len: node.len() }).collect())
    }

    fn read_at(&self, offset: u64, buffer: &mut [u8]) -> Result<usize, FsError> {
        let RamNode::File(data) = self else { return Err(FsError::IsADirectory) };
        let data = data.lock();
        let start = usize::try_from(offset).map_or(data.len(), |offset| offset.min(data.len()));
        let count = buffer.len().min(data.len() - start);
        buffer[..count].copy_from_slice(&data[start..start + count]);
        Ok(count)
    }

    fn write_at(&self, offset: u64, bytes: &[u8]) -> Result<usize, FsError> {
        let RamNode::File(data) = self else { return Err(FsError::IsADirectory) };
        if bytes.is_empty() {
            return Ok(0);
        }
        let start = usize::try_from(offset).map_err(|_| FsError::NoSpace)?;
        let end = start.checked_add(bytes.len()).ok_or(FsError::NoSpace)?;
        let mut data = data.lock();
        if end > data.len() {
            resize(&mut data, end)?;
        }
        data[start..end].copy_from_slice(bytes);
        Ok(bytes.len())
    }

    fn truncate(&self, length: u64) -> Result<(), FsError> {
        let RamNode::File(data) = self else { return Err(FsError::IsADirectory) };
        resize(&mut data.lock(), usize::try_from(length).map_err(|_| FsError::NoSpace)?)
    }

    fn create(&self, name: &str, kind: NodeKind) -> Result<Arc<dyn Node>, FsError> {
        let RamNode::Directory(children) = self else { return Err(FsError::NotADirectory) };
        let mut children = children.lock();
        let children = children.as_mut().ok_or(FsError::NotFound)?;
        if children.contains_key(name) {
            return Err(FsError::AlreadyExists);
        }
        let node = Arc::new(RamNode::new(kind));
        children.insert(name.into(), node.clone());
        Ok(node)
    }

    fn rename(&self, name: &str, target: &dyn Node, new_name: &str) -> Result<(), FsError> {
        let RamNode::Directory(children) = self else { return Err(FsError::NotADirectory) };
        let target: &dyn Any = target;
        let target = target.downcast_ref::<RamNode>().ok_or(FsError::CrossDevice)?;
        let child = children.lock().as_ref().and_then(|children| children.get(name).cloned());
        let child = child.ok_or(FsError::NotFound)?;
        if core::ptr::eq(self, target) && name == new_name {
            return Ok(());
        }
        // Never two directory locks at once. The VFS keeps removals and other
        // renames out meanwhile.
        target.insert(new_name, child)?;
        if let Some(children) = children.lock().as_mut() {
            children.remove(name);
        }
        Ok(())
    }

    fn remove(&self, name: &str) -> Result<(), FsError> {
        let RamNode::Directory(children) = self else { return Err(FsError::NotADirectory) };
        let mut children = children.lock();
        let children = children.as_mut().ok_or(FsError::NotFound)?;
        let child = children.get(name).ok_or(FsError::NotFound)?;
        // Locks are only ever taken from parent to child.
        if let RamNode::Directory(grandchildren) = &**child {
            let mut grandchildren = grandchildren.lock();
            if grandchildren.as_ref().is_some_and(|map| !map.is_empty()) {
                return Err(FsError::NotEmpty);
            }
            *grandchildren = None;
        }
        children.remove(name);
        Ok(())
    }
}
