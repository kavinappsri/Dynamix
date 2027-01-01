use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::block::BlockDevice;
use crate::partition::{self, Kind, Partition, TableError};
use crate::probe::{self, Format};
use crate::sync::Mutex;

pub struct Volume {
    pub name: String,
    /// An identifier read from the disk. Not every disk has one
    pub id: Option<String>,
    pub device: &'static dyn BlockDevice,
    /// The table entry, for a partition.
    pub partition: Option<Kind>,
    pub format: Option<Format>,
    /// A disk that has partitions
    pub is_partitioned: bool,
}

pub struct Volumes {
    list: Mutex<Vec<Arc<Volume>>>,
}

impl Default for Volumes {
    fn default() -> Self {
        Self::new()
    }
}

impl Volumes {
    pub const fn new() -> Volumes {
        Volumes { list: Mutex::new(Vec::new()) }
    }

    /// Adds `disk` as number `number`, with its partitions. On an error the
    /// disk itself is still added.
    pub fn add_disk(&self, number: usize, disk: &'static dyn BlockDevice) -> Result<(), TableError> {
        let (entries, result) = match partition::scan(disk) {
            Ok(entries) => (entries, Ok(())),
            Err(error) => (Vec::new(), Err(error)),
        };

        // A table that cannot be read may still be there, so treat the disk as
        // partitioned then too.
        let is_partitioned = !entries.is_empty() || result.is_err();
        let format = if is_partitioned { None } else { probe::probe(disk).unwrap_or(None) };
        let mut found = Vec::new();
        found.push(Volume {
            name: format!("disk{number}"),
            id: format.and_then(serial),
            device: disk,
            partition: None,
            format,
            is_partitioned,
        });

        for entry in entries {
            let Some(partition) = Partition::new(disk, &entry) else { continue };
            let device: &'static dyn BlockDevice = Box::leak(Box::new(partition));
            let id = match &entry.kind {
                Kind::Gpt { id, .. } => Some(format!("{id}")),
                Kind::Mbr { disk_signature: 0, .. } => None,
                Kind::Mbr { disk_signature, .. } => Some(format!("{disk_signature:08x}-{:02x}", entry.number)),
            };
            found.push(Volume {
                name: format!("disk{number}p{}", entry.number),
                id,
                device,
                partition: Some(entry.kind),
                format: probe::probe(device).unwrap_or(None),
                is_partitioned: false,
            });
        }

        self.list.lock().extend(found.into_iter().map(Arc::new));
        result
    }

    pub fn all(&self) -> Vec<Arc<Volume>> {
        self.list.lock().clone()
    }

    /// Finds a volume by name or identifier. An identifier that two volumes
    /// share, finds neither.
    pub fn find(&self, wanted: &str) -> Option<Arc<Volume>> {
        let list = self.list.lock();
        if let Some(volume) = list.iter().find(|volume| volume.name == wanted) {
            return Some(volume.clone());
        }
        let mut matches = list.iter().filter(|volume| volume.id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(wanted)));
        match (matches.next(), matches.next()) {
            (Some(volume), None) => Some(volume.clone()),
            _ => None,
        }
    }
}

/// The volume serial number of a FAT filesystem, as other systems write it.
fn serial(format: Format) -> Option<String> {
    match format {
        Format::Fat32 { serial } | Format::Fat16 { serial } => {
            Some(format!("{:04X}-{:04X}", serial >> 16, serial & 0xffff))
        }
        _ => None,
    }
}
