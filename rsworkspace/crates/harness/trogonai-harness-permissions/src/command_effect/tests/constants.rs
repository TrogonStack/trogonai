pub(super) const DATA_CLASSES: [&str; 6] = ["", "-leading", "100%", r"\x41", "printable ASCII", "caf\u{e9}"];

pub(super) const ZERO_DATA_FORMATS: [&str; 5] = ["x", "hello world", r"hello\n", "%%", r"literal\npercent:%%"];

pub(super) const ONE_DATA_FORMATS: [&str; 4] = ["%s", "prefix:%s", "%s:suffix", r"a\n%%:%s"];

pub(super) const REJECTED_FORMATS: [&str; 15] = [
    "", "-leading", "%b", "%q", "%d", "%-s", "%1s", "%.1s", "%1$s", r"\t", r"\c", r"\101", r"\x41", "%", r"\",
];
