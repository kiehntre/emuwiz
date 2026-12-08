use super::*;
use std::os::unix::fs::{MetadataExt, symlink};
use tempfile::{TempDir, tempdir};
use zip::{ZipWriter, write::SimpleFileOptions};

/// A synthetic stand-in for the official files: a small "image" and a zip
/// holding it under the official member name, pinned like the real ones.
struct Synthetic {
    dir: TempDir,
    pin: Pin,
    image: Vec<u8>,
    qcow2: PathBuf,
    zip: PathBuf,
}

fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

fn zip_of(name: &str, bytes: &[u8]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file(name, SimpleFileOptions::default())
        .unwrap();
    writer.write_all(bytes).unwrap();
    writer.finish().unwrap().into_inner()
}

fn synthetic() -> Synthetic {
    let dir = tempdir().unwrap();
    let image: Vec<u8> = b"QFI\xfb"
        .iter()
        .copied()
        .chain((0..40_000u32).map(|n| (n % 251) as u8))
        .collect();
    let archive = zip_of(FILE_NAME, &image);
    let pin = Pin {
        qcow2_sha256: leak(sha256_hex(&image)),
        qcow2_bytes: image.len() as u64,
        zip_sha256: leak(sha256_hex(&archive)),
        zip_bytes: archive.len() as u64,
    };
    let qcow2 = dir.path().join("supplied.qcow2");
    let zip = dir.path().join("supplied.zip");
    fs::write(&qcow2, &image).unwrap();
    fs::write(&zip, &archive).unwrap();
    Synthetic {
        dir,
        pin,
        image,
        qcow2,
        zip,
    }
}

#[test]
fn the_pinned_image_is_accepted_as_qcow2_or_zip_and_stored_read_only() {
    for from_zip in [false, true] {
        let files = synthetic();
        let data = files.dir.path().join("data");
        let supplied = if from_zip { &files.zip } else { &files.qcow2 };
        assert_eq!(stored_with(&data, &files.pin), None);
        let stored = store_with(supplied, &data, &files.pin).unwrap();
        assert_eq!(stored, Stored::New(stored_path(&data)));
        assert_eq!(fs::read(stored.path()).unwrap(), files.image);
        assert_eq!(fs::metadata(stored.path()).unwrap().mode() & 0o777, 0o444);
        assert_eq!(stored_with(&data, &files.pin), Some(stored_path(&data)));
        // The supplied file is only read, and no private name is left.
        assert!(supplied.is_file());
        assert_eq!(fs::read_dir(data.join(FOLDER)).unwrap().count(), 1);
        // Supplying it again writes nothing.
        let inode = fs::metadata(stored.path()).unwrap().ino();
        assert_eq!(
            store_with(&files.zip, &data, &files.pin).unwrap(),
            Stored::AlreadyThere(stored_path(&data))
        );
        assert_eq!(fs::metadata(stored.path()).unwrap().ino(), inode);
    }
}

#[test]
fn other_bytes_sizes_links_and_archives_are_rejected_and_nothing_is_stored() {
    let files = synthetic();
    let data = files.dir.path().join("data");
    let store = |path: &Path| store_with(path, &data, &files.pin);

    let mut changed = files.image.clone();
    changed[100] ^= 1;
    let path = files.dir.path().join("changed.qcow2");
    fs::write(&path, &changed).unwrap();
    assert_eq!(store(&path), Err(BlankHddError::WrongHash));

    fs::write(&path, &files.image[1..]).unwrap();
    assert_eq!(
        store(&path),
        Err(BlankHddError::WrongSize {
            actual: files.pin.qcow2_bytes - 1
        })
    );

    let link = files.dir.path().join("link.qcow2");
    symlink(&files.qcow2, &link).unwrap();
    assert_eq!(store(&link), Err(BlankHddError::NotARegularFile(link)));
    assert!(matches!(
        store(&files.dir.path().join("missing")),
        Err(BlankHddError::Io(_))
    ));

    // The pinned archive bytes, but the image inside is not the pinned one.
    let other = zip_of(FILE_NAME, &changed);
    let other_path = files.dir.path().join("other.zip");
    fs::write(&other_path, &other).unwrap();
    let pin = Pin {
        zip_sha256: leak(sha256_hex(&other)),
        zip_bytes: other.len() as u64,
        ..files.pin
    };
    assert_eq!(
        store_with(&other_path, &data, &pin),
        Err(BlankHddError::WrongHash)
    );
    // The pinned archive bytes without the official member name.
    let unnamed = zip_of("other.qcow2", &files.image);
    fs::write(&other_path, &unnamed).unwrap();
    let pin = Pin {
        zip_sha256: leak(sha256_hex(&unnamed)),
        zip_bytes: unnamed.len() as u64,
        ..files.pin
    };
    assert!(matches!(
        store_with(&other_path, &data, &pin),
        Err(BlankHddError::ArchiveUnreadable(_))
    ));
    assert!(!data.exists());
}

#[test]
fn something_else_at_the_stored_name_is_never_overwritten_or_handed_out() {
    let files = synthetic();
    let data = files.dir.path().join("data");
    fs::create_dir_all(data.join(FOLDER)).unwrap();
    fs::write(stored_path(&data), b"not the image").unwrap();
    assert_eq!(
        store_with(&files.qcow2, &data, &files.pin),
        Err(BlankHddError::StoreOccupied(stored_path(&data)))
    );
    assert_eq!(fs::read(stored_path(&data)).unwrap(), b"not the image");
    assert_eq!(stored_with(&data, &files.pin), None);

    // A stored image that was changed afterwards is not handed out either.
    let data = files.dir.path().join("data2");
    let stored = store_with(&files.qcow2, &data, &files.pin).unwrap();
    fs::set_permissions(stored.path(), fs::Permissions::from_mode(0o600)).unwrap();
    let mut changed = files.image.clone();
    changed[7] ^= 0x80;
    fs::write(stored.path(), &changed).unwrap();
    assert_eq!(stored_with(&data, &files.pin), None);
}

#[test]
fn the_official_pin_is_well_formed_and_the_public_route_uses_it() {
    for hash in [OFFICIAL.qcow2_sha256, OFFICIAL.zip_sha256] {
        assert_eq!(hash.len(), 64);
        assert!(
            hash.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
    }
    assert!(
        SOURCE_URL.starts_with("https://github.com/xemu-project/xemu-hdd-image/releases/download/")
    );
    // A file of the official size with other bytes is refused by the public route.
    let dir = tempdir().unwrap();
    let path = dir.path().join("xbox_hdd.qcow2.zip");
    fs::write(&path, vec![0u8; OFFICIAL.zip_bytes as usize]).unwrap();
    let data = dir.path().join("data");
    assert_eq!(store_supplied(&path, &data), Err(BlankHddError::WrongHash));
    assert_eq!(stored(&data), None);
}

/// The real published archive, when a copy is supplied by path
/// (`EMUWIZ_TEST_XEMU_BLANK_HDD_ZIP`); not downloaded by the test.
#[test]
#[ignore = "needs the official archive supplied by path"]
fn the_official_archive_is_accepted() {
    let supplied = PathBuf::from(std::env::var_os("EMUWIZ_TEST_XEMU_BLANK_HDD_ZIP").unwrap());
    let dir = tempdir().unwrap();
    let stored_image = store_supplied(&supplied, dir.path()).unwrap();
    assert_eq!(stored(dir.path()).as_deref(), Some(stored_image.path()));
    assert_eq!(
        fs::metadata(stored_image.path()).unwrap().len(),
        OFFICIAL.qcow2_bytes
    );
}
