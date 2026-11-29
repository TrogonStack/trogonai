use std::time::Duration;

/// How long a file copy is given before the copy is called off.
///
/// It is a deadline rather than a wait because the pasteboard server, not the script, decides
/// when the write finishes, and a copy nobody is waiting for any more is worth less than a
/// session that keeps answering.
pub const FILE_COPY_DEADLINE: Duration = Duration::from_secs(5);

/// The one line of AppleScript that reads the pasteboard's picture.
///
/// Asking for the value itself skips the file, the directory it needed and the cleanup that
/// went with it: `osascript` prints a raw record for a value it cannot render as text, and a
/// PNG is one of those.
pub(super) const CLIPBOARD_IMAGE_SCRIPT: &str = "the clipboard as «class PNGf»";

/// It publishes the file eagerly under both types a macOS paste target looks
/// for, then reads both back and throws if either is not what it wrote. The
/// eager publish is the point: the pasteboard server has to own the value
/// outright, because the process that put it there is gone a moment later.
pub(super) const PASTEBOARD_SCRIPT: &str = r#"function run(argv) {
  ObjC.import("AppKit");
  var url = $.NSURL.fileURLWithPath(argv[0]).standardizedURL;
  var expected = ObjC.unwrap(url.absoluteString);
  var pb = $.NSPasteboard.generalPasteboard;
  pb.clearContents;
  if (!pb.setStringForType(expected, "public.file-url")) {
    throw new Error("public.file-url materialization failed");
  }
  var files = $.NSArray.arrayWithObject(argv[0]);
  if (!pb.setPropertyListForType(files, "NSFilenamesPboardType")) {
    throw new Error("NSFilenamesPboardType materialization failed");
  }
  var copiedValue = pb.stringForType("public.file-url");
  if (!copiedValue) throw new Error("public.file-url readback missing");
  var copied = ObjC.unwrap(copiedValue);
  if (copied !== expected) throw new Error("public.file-url readback mismatch");
  var copiedFiles = ObjC.deepUnwrap(pb.propertyListForType("NSFilenamesPboardType"));
  if (!copiedFiles || copiedFiles.length !== 1 || copiedFiles[0] !== argv[0]) {
    throw new Error("NSFilenamesPboardType readback mismatch");
  }
}"#;
