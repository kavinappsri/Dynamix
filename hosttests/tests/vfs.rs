use std::sync::Arc;

use filesystem::ramfs::RamFs;
use filesystem::vfs::{FsError, NodeKind, Vfs, normalize};

fn vfs() -> Vfs {
    let vfs = Vfs::new();
    vfs.mount("/", "ram", Arc::new(RamFs::new())).unwrap();
    vfs.create("/mnt", NodeKind::Directory).unwrap();
    vfs.create("/File", NodeKind::File).unwrap();
    vfs
}

fn error<T>(result: Result<T, FsError>) -> FsError {
    result.err().expect("expected an error")
}

#[test]
fn nothing_resolves_before_the_root_is_mounted() {
    assert_eq!(error(Vfs::new().open("/")), FsError::NotFound);
    assert_eq!(error(Vfs::new().mount("/mnt", "ram", Arc::new(RamFs::new()))), FsError::NotFound);
}

#[test]
fn paths_are_walked_with_dots_and_case() {
    let vfs = vfs();
    for path in ["/File", "//File", "/mnt/../File", "/../../File", "/./File"] {
        assert_eq!(vfs.open(path).unwrap().kind(), NodeKind::File, "{path}");
    }
    assert_eq!(error(vfs.open("/file")), FsError::NotFound);
    assert_eq!(error(vfs.open("File")), FsError::InvalidPath);
    assert_eq!(error(vfs.open("/File/")), FsError::NotADirectory);
    assert_eq!(error(vfs.open("/File/..")), FsError::NotADirectory);
}

#[test]
fn files_keep_what_is_written() {
    let vfs = vfs();
    vfs.open("/File").unwrap().write_at(3, b"abc").unwrap();
    let mut data = [1; 8];
    assert_eq!(vfs.open("/File").unwrap().read_at(0, &mut data), Ok(6));
    assert_eq!(&data[..6], b"\0\0\0abc");
    assert_eq!(vfs.open("/File").unwrap().read_at(100, &mut data), Ok(0));
    assert_eq!(vfs.open("/File").unwrap().write_at(u64::MAX, b"a"), Err(FsError::NoSpace));
}

#[test]
fn a_mount_hides_the_directory_and_keeps_it_busy() {
    let vfs = vfs();
    vfs.create("/mnt/under", NodeKind::File).unwrap();
    vfs.mount("/mnt", "ram", Arc::new(RamFs::new())).unwrap();
    assert_eq!(error(vfs.open("/mnt/under")), FsError::NotFound);
    assert_eq!(error(vfs.mount("/mnt/", "ram", Arc::new(RamFs::new()))), FsError::Busy);
    assert_eq!(vfs.remove("/mnt"), Err(FsError::Busy));

    vfs.create("/mnt/inner", NodeKind::Directory).unwrap();
    vfs.mount("/mnt/inner", "ram", Arc::new(RamFs::new())).unwrap();
    assert_eq!(vfs.unmount("/mnt"), Err(FsError::Busy));
    assert!(vfs.open("/mnt/inner/../../File").is_ok());

    vfs.unmount("/mnt/inner").unwrap();
    vfs.unmount("/mnt").unwrap();
    assert!(vfs.open("/mnt/under").is_ok());
}

#[test]
fn only_empty_directories_are_removed() {
    let vfs = vfs();
    vfs.create("/mnt/a", NodeKind::File).unwrap();
    assert_eq!(vfs.remove("/mnt"), Err(FsError::NotEmpty));
    vfs.remove("/mnt/a").unwrap();
    let detached = vfs.open("/mnt").unwrap();
    vfs.remove("/mnt/").unwrap();
    assert_eq!(error(detached.create("late", NodeKind::File)), FsError::NotFound);
    assert_eq!(vfs.remove("/"), Err(FsError::InvalidPath));
}

#[test]
fn renaming_moves_within_one_filesystem() {
    let vfs = vfs();
    vfs.create("/dir", NodeKind::Directory).unwrap();
    vfs.open("/File").unwrap().write_at(0, b"kept").unwrap();
    vfs.rename("/File", "/dir/file").unwrap();
    assert_eq!(error(vfs.open("/File")), FsError::NotFound);
    assert_eq!(vfs.open("/dir/file").unwrap().len(), 4);
    assert_eq!(vfs.rename("/dir/file", "/mnt"), Err(FsError::AlreadyExists));
    assert_eq!(vfs.rename("/dir/file", "/dir/file"), Ok(()));
    assert_eq!(vfs.rename("/dir", "/dir/inside"), Err(FsError::InvalidPath));
    vfs.create("/dir/sub", NodeKind::Directory).unwrap();
    assert_eq!(vfs.rename("/dir", "/dir/sub/inside"), Err(FsError::InvalidPath));

    vfs.create("/dir/sub/point", NodeKind::Directory).unwrap();
    vfs.mount("/dir/sub/point", "ram", Arc::new(RamFs::new())).unwrap();
    assert_eq!(vfs.rename("/dir", "/moved"), Err(FsError::Busy));
    assert_eq!(vfs.rename("/dir/sub/point", "/moved"), Err(FsError::Busy));
    assert_eq!(vfs.rename("/dir/file", "/dir/sub/point/file"), Err(FsError::CrossDevice));
}

#[test]
fn paths_are_normalized() {
    for (path, normal) in [("/", "/"), ("//a/./b/", "/a/b"), ("/a/b/..", "/a"), ("/..", "/")] {
        assert_eq!(normalize(path), normal);
    }
}
