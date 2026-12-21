use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\ntrogonai-image-small";
const JPEG: &[u8] = b"\xff\xd8\xfftrogonai-jpeg-small";

fn snapshots() -> (Arc<MemoryPrivateDir>, SnapshotDirectory) {
    let parent = MemoryPrivateDir::new();
    let dir = parent.put_dir("snapshots", Mode::PRIVATE_DIR);
    let directory = SnapshotDirectory::new(dir, "/state/snapshots");
    (parent, directory)
}

fn reader_over(files: MemoryFileSystem) -> ImageReader {
    ImageReader::new(Arc::new(files))
}

fn image(id: usize, path: &str) -> ImageAttachment {
    ImageAttachment {
        id,
        path: path.to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

fn digest_of(bytes: &[u8]) -> String {
    trogonai_harness_types::hex::encode(&Sha256::digest(bytes))
}

#[test]
fn a_captured_image_is_filed_under_a_name_carrying_its_digest() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let mut attachment = image(1, "/work/a.png");

    futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect("a readable png is captured");

    let digest = digest_of(PNG);
    assert_eq!(
        attachment.snapshot_path.as_deref(),
        Some(format!("/state/snapshots/image-1-{}.bin", &digest[..16]).as_str())
    );
    assert_eq!(attachment.snapshot_sha256.as_deref(), Some(digest.as_str()));
    assert_eq!(attachment.media_type, "image/png");
}

#[test]
fn a_capture_leaves_exactly_one_file_behind_and_no_staging_name() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let mut attachment = image(1, "/work/a.png");

    futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect("a readable png is captured");

    let names = futures_executor::block_on(snapshots.handle().children()).expect("the directory lists");
    assert_eq!(names.len(), 1);
    assert!(names[0].as_str().starts_with("image-1-"));
}

#[test]
fn the_format_recorded_is_the_one_the_bytes_admit_to_and_not_the_one_claimed() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", JPEG.to_vec()));
    let mut attachment = image(1, "/work/a.png");

    futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect("a jpeg misnamed as a png is still a jpeg");

    assert_eq!(attachment.media_type, "image/jpeg");
}

#[test]
fn an_image_with_no_id_has_no_name_to_be_filed_under() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let mut attachment = image(0, "/work/a.png");

    let failure = futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect_err("an unnumbered image is refused");

    assert_eq!(failure, SnapshotFailureError::InvalidImageId);
    assert_eq!(failure.label(), "InvalidImageId");
}

#[test]
fn a_source_that_is_not_an_image_leaves_nothing_staged_behind() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_file("/work/a.png", "plain text"));
    let mut attachment = image(1, "/work/a.png");

    let failure = futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect_err("text is not an image");

    assert_eq!(failure, SnapshotFailureError::UnsupportedFormat);
    let names = futures_executor::block_on(snapshots.handle().children()).expect("the directory lists");
    assert!(names.is_empty());
    assert_eq!(attachment.snapshot_path, None);
}

#[test]
fn a_cancelled_capture_leaves_nothing_staged_behind() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let cancel = trogonai_harness_host::CancelToken::new();
    cancel.cancel();
    let mut attachment = image(1, "/work/a.png");

    let failure = futures_executor::block_on(snapshots.capture(
        &reader,
        &mut attachment,
        &CaptureBudget::unbounded().cancelled_by(cancel),
    ))
    .expect_err("a cancelled capture stops");

    assert_eq!(
        failure,
        SnapshotFailureError::Abandoned(CaptureAbandonedError::Cancelled)
    );
    let names = futures_executor::block_on(snapshots.handle().children()).expect("the directory lists");
    assert!(names.is_empty());
}

#[test]
fn a_second_capture_of_different_bytes_lets_go_of_the_snapshot_it_replaced() {
    let (_parent, snapshots) = snapshots();
    let files = MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec());
    let reader = reader_over(files);
    let mut attachment = image(1, "/work/a.png");
    futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect("the first capture lands");
    let first = attachment.snapshot_path.clone().expect("a first snapshot");

    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", JPEG.to_vec()));
    futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect("the second capture lands");

    assert_ne!(attachment.snapshot_path.as_deref(), Some(first.as_str()));
    let names = futures_executor::block_on(snapshots.handle().children()).expect("the directory lists");
    assert_eq!(names.len(), 1);
}

#[test]
fn a_second_capture_of_the_same_bytes_keeps_the_one_file_it_already_wrote() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let mut attachment = image(1, "/work/a.png");
    futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect("the first capture lands");
    let first = attachment.snapshot_path.clone().expect("a first snapshot");

    futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect("the second capture lands");

    assert_eq!(attachment.snapshot_path, Some(first));
    let names = futures_executor::block_on(snapshots.handle().children()).expect("the directory lists");
    assert_eq!(names.len(), 1);
}

#[test]
fn a_captured_snapshot_reads_back_as_the_bytes_that_were_captured() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let mut attachment = image(1, "/work/a.png");
    futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect("the capture lands");

    let verified = futures_executor::block_on(snapshots.load_verified(&attachment, &CaptureBudget::unbounded()))
        .expect("a snapshot trogonai wrote verifies");

    assert_eq!(verified.bytes(), PNG);
    assert_eq!(verified.media_type(), "image/png");
}

#[test]
fn a_snapshot_somebody_rewrote_no_longer_matches_the_digest_recorded_with_it() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let mut attachment = image(1, "/work/a.png");
    futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect("the capture lands");

    let name = snapshots
        .leaf_within(attachment.snapshot_path.as_deref().expect("a snapshot"))
        .expect("the snapshot is in this directory");
    let handle = snapshots.handle().clone();
    let mut file = futures_executor::block_on(handle.open_existing_child_file(&name))
        .expect("the file opens")
        .expect("the file is there");
    futures_executor::block_on(file.write_at(0, JPEG)).expect("the file is rewritten");
    futures_executor::block_on(file.set_length(JPEG.len() as u64)).expect("the file is cut");

    let failure = futures_executor::block_on(snapshots.load_verified(&attachment, &CaptureBudget::unbounded()))
        .expect_err("rewritten bytes do not verify");

    assert_eq!(failure, SnapshotFailureError::Corrupt);
}

#[test]
fn a_snapshot_path_outside_this_directory_is_never_opened() {
    let (_parent, snapshots) = snapshots();
    let attachment = ImageAttachment {
        id: 1,
        path: "/work/a.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some("/elsewhere/image-1-0000000000000000.bin".to_owned()),
        snapshot_sha256: Some(digest_of(PNG)),
    };

    let failure = futures_executor::block_on(snapshots.load_verified(&attachment, &CaptureBudget::unbounded()))
        .expect_err("a path this directory does not hold is refused");

    assert_eq!(failure, SnapshotFailureError::PathUnsafe);
    assert_eq!(failure.label(), "ImageSnapshotPathUnsafe");
}

#[test]
fn a_digest_that_is_not_a_sha256_is_refused_before_the_file_is_opened() {
    let (_parent, snapshots) = snapshots();
    let attachment = ImageAttachment {
        id: 1,
        path: "/work/a.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: Some("/state/snapshots/image-1-short.bin".to_owned()),
        snapshot_sha256: Some("abc".to_owned()),
    };

    let failure = futures_executor::block_on(snapshots.load_verified(&attachment, &CaptureBudget::unbounded()))
        .expect_err("a digest no sha256 could be is refused");

    assert_eq!(failure, SnapshotFailureError::InvalidDigest);
}

#[test]
fn an_image_that_recorded_no_snapshot_has_nothing_to_load() {
    let (_parent, snapshots) = snapshots();

    let failure =
        futures_executor::block_on(snapshots.load_verified(&image(1, "/work/a.png"), &CaptureBudget::unbounded()))
            .expect_err("nothing was recorded");

    assert_eq!(failure, SnapshotFailureError::MissingSnapshot);
}

#[test]
fn a_copy_carries_the_same_bytes_under_the_new_images_own_name() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let mut attachment = image(1, "/work/a.png");
    futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect("the capture lands");

    let copy = futures_executor::block_on(snapshots.copy_verified(&attachment, 7)).expect("a verified snapshot copies");

    assert_eq!(copy.id, 7);
    assert_eq!(copy.snapshot_sha256, attachment.snapshot_sha256);
    assert_eq!(copy.media_type, "image/png");
    assert_ne!(copy.snapshot_path, attachment.snapshot_path);
    let verified = futures_executor::block_on(snapshots.load_verified(&copy, &CaptureBudget::unbounded()))
        .expect("the copy verifies on its own");
    assert_eq!(verified.bytes(), PNG);
}

#[test]
fn a_copy_for_an_image_with_no_id_is_refused() {
    let (_parent, snapshots) = snapshots();

    let failure = futures_executor::block_on(snapshots.copy_verified(&image(1, "/a.png"), 0))
        .expect_err("an unnumbered copy is refused");

    assert_eq!(failure, SnapshotFailureError::InvalidImageId);
}

#[test]
fn discarding_a_snapshot_removes_the_file_and_forgets_the_record_of_it() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let mut attachment = image(1, "/work/a.png");
    futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect("the capture lands");

    futures_executor::block_on(snapshots.discard_snapshot(&mut attachment));

    assert_eq!(attachment.snapshot_path, None);
    assert_eq!(attachment.snapshot_sha256, None);
    let names = futures_executor::block_on(snapshots.handle().children()).expect("the directory lists");
    assert!(names.is_empty());
}

#[test]
fn two_images_sharing_one_snapshot_let_it_go_once() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let mut attachment = image(1, "/work/a.png");
    futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect("the capture lands");
    let mut pair = [attachment.clone(), attachment];

    futures_executor::block_on(snapshots.discard_snapshots(&mut pair));

    assert!(pair.iter().all(|image| image.snapshot_path.is_none()));
    let names = futures_executor::block_on(snapshots.handle().children()).expect("the directory lists");
    assert!(names.is_empty());
}

#[test]
fn a_snapshot_something_still_points_at_is_left_where_it_is() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let mut attachment = image(1, "/work/a.png");
    futures_executor::block_on(snapshots.capture(&reader, &mut attachment, &CaptureBudget::unbounded()))
        .expect("the capture lands");
    let retained = [attachment.clone()];

    futures_executor::block_on(snapshots.delete_unreferenced(&[attachment], &retained));

    let names = futures_executor::block_on(snapshots.handle().children()).expect("the directory lists");
    assert_eq!(names.len(), 1);
}

#[test]
fn one_image_failing_rolls_back_the_snapshots_taken_before_it() {
    let (_parent, snapshots) = snapshots();
    let files = MemoryFileSystem::new()
        .with_bytes("/work/a.png", PNG.to_vec())
        .with_file("/work/b.png", "plain text");
    let reader = reader_over(files);
    let mut attachments = [image(1, "/work/a.png"), image(2, "/work/b.png")];

    let failure =
        futures_executor::block_on(snapshots.capture_all(&reader, &mut attachments, &CaptureBudget::unbounded()))
            .expect_err("the second image is not an image");

    assert_eq!(failure, SnapshotFailureError::UnsupportedFormat);
    assert!(attachments.iter().all(|image| image.snapshot_path.is_none()));
    let names = futures_executor::block_on(snapshots.handle().children()).expect("the directory lists");
    assert!(names.is_empty());
}

#[test]
fn a_bound_capture_refuses_a_file_that_was_swapped_after_it_was_admitted() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let admitted = futures_executor::block_on(reader.open_vision_regular_file(Path::new("/work/a.png")))
        .expect("the file is admitted");
    let stale = trogonai_harness_types::FileIdentity {
        birth: trogonai_harness_types::FileBirth::Unreported,
        device: admitted.identity.device,
        inode: admitted.identity.inode + 1,
        kind: admitted.identity.kind,
    };

    let failure = futures_executor::block_on(snapshots.capture_bound(
        &reader,
        Path::new("/work/a.png"),
        stale,
        1,
        &CaptureBudget::unbounded(),
    ))
    .expect_err("a different file is not the one that was admitted");

    assert_eq!(failure, SnapshotFailureError::TargetChanged);
    assert_eq!(failure.label(), "ImageTargetChanged");
}

#[test]
fn a_bound_capture_of_the_file_that_was_admitted_lands() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new().with_bytes("/work/a.png", PNG.to_vec()));
    let admitted = futures_executor::block_on(reader.open_vision_regular_file(Path::new("/work/a.png")))
        .expect("the file is admitted");

    let attachment = futures_executor::block_on(snapshots.capture_bound(
        &reader,
        Path::new("/work/a.png"),
        admitted.identity,
        3,
        &CaptureBudget::unbounded(),
    ))
    .expect("the admitted file is captured");

    assert_eq!(attachment.id, 3);
    assert_eq!(attachment.media_type, "image/png");
    assert_eq!(attachment.snapshot_sha256, Some(digest_of(PNG)));
}

#[test]
fn a_bound_capture_of_a_relative_path_is_refused_before_anything_is_opened() {
    let (_parent, snapshots) = snapshots();
    let reader = reader_over(MemoryFileSystem::new());

    let failure = futures_executor::block_on(snapshots.capture_bound(
        &reader,
        Path::new("a.png"),
        trogonai_harness_types::FileIdentity {
            birth: trogonai_harness_types::FileBirth::Unreported,
            device: 0,
            inode: 0,
            kind: trogonai_harness_types::FileKind::File,
        },
        1,
        &CaptureBudget::unbounded(),
    ))
    .expect_err("a bound capture names its file absolutely");

    assert_eq!(failure, SnapshotFailureError::InvalidPath);
}

#[test]
fn a_temporary_directory_takes_the_name_the_entropy_gives_it() {
    let parent = MemoryPrivateDir::new();
    let entropy = trogonai_harness_host::memory::FixedEntropy::repeating([0xab]);
    let handle: Arc<dyn PrivateDirHandle> = parent.clone();

    let made = futures_executor::block_on(create_temp_snapshot_dir(&handle, "/tmp", &entropy))
        .expect("a name nothing is using is found");

    assert_eq!(made.path(), Path::new("/tmp/trogonai-image-snapshots-abababababababab"));
    assert_eq!(
        parent.names(),
        vec!["trogonai-image-snapshots-abababababababab".to_owned()]
    );
}

#[test]
fn temporary_directory_names_are_one_length_whatever_the_entropy() {
    let parent = MemoryPrivateDir::new();
    let entropy = trogonai_harness_host::memory::FixedEntropy::repeating([0x00]);
    let handle: Arc<dyn PrivateDirHandle> = parent.clone();

    let made = futures_executor::block_on(create_temp_snapshot_dir(&handle, "/tmp", &entropy))
        .expect("a name nothing is using is found");

    assert_eq!(made.path(), Path::new("/tmp/trogonai-image-snapshots-0000000000000000"));
}

#[test]
fn a_temporary_directory_whose_every_name_is_taken_reports_that_rather_than_sharing_one() {
    let parent = MemoryPrivateDir::new();
    parent.put_dir("trogonai-image-snapshots-abababababababab", Mode::PRIVATE_DIR);
    let entropy = trogonai_harness_host::memory::FixedEntropy::repeating([0xab]);
    let handle: Arc<dyn PrivateDirHandle> = parent.clone();

    let failure = futures_executor::block_on(create_temp_snapshot_dir(&handle, "/tmp", &entropy))
        .expect_err("every name is taken");

    assert_eq!(failure, SnapshotFailureError::DirectoryTaken);
}

#[test]
fn cleaning_up_a_snapshot_directory_takes_everything_under_it() {
    let parent = MemoryPrivateDir::new();
    let dir = parent.put_dir("snapshots", Mode::PRIVATE_DIR);
    dir.put_file("image-1-abc.bin", PNG.to_vec(), Mode::PRIVATE_FILE);
    let handle: Arc<dyn PrivateDirHandle> = parent.clone();

    futures_executor::block_on(cleanup_snapshot_dir(&handle, "snapshots", &Tracer::disabled()));

    assert!(parent.names().is_empty());
}

#[test]
fn cleaning_up_a_directory_that_was_never_made_does_nothing_at_all() {
    let parent = MemoryPrivateDir::new();
    let handle: Arc<dyn PrivateDirHandle> = parent.clone();

    futures_executor::block_on(cleanup_snapshot_dir(&handle, "", &Tracer::disabled()));

    assert!(parent.names().is_empty());
}

#[test]
fn a_directory_that_is_already_there_is_opened_rather_than_replaced() {
    let parent = MemoryPrivateDir::new();
    let existing = parent.put_dir("snapshots", Mode::PRIVATE_DIR);
    existing.put_file("keep.bin", PNG.to_vec(), Mode::PRIVATE_FILE);
    let handle: Arc<dyn PrivateDirHandle> = parent.clone();

    let opened = futures_executor::block_on(SnapshotDirectory::open_or_create(&handle, "/state", "snapshots"))
        .expect("an existing directory opens");

    let names = futures_executor::block_on(opened.handle().children()).expect("the directory lists");
    assert_eq!(names.len(), 1);
    assert_eq!(opened.path(), Path::new("/state/snapshots"));
}

#[test]
fn a_snapshot_directory_named_by_a_path_rather_than_a_name_is_refused() {
    let parent = MemoryPrivateDir::new();
    let handle: Arc<dyn PrivateDirHandle> = parent.clone();

    let failure = futures_executor::block_on(SnapshotDirectory::open_or_create(&handle, "/state", "nested/snapshots"))
        .expect_err("a name is not a path");

    assert_eq!(failure, SnapshotFailureError::PathUnsafe);
}
