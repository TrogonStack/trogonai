use super::*;

#[test]
fn an_operand_never_reads_as_an_option_or_stdin() -> Result<(), GuestPathError> {
    for (path, operand) in [
        ("/etc/passwd", "/etc/passwd"),
        ("-", "./-"),
        ("-rf", "./-rf"),
        ("a/b", "./a/b"),
    ] {
        assert_eq!(GuestPath::new(path)?.as_operand(), operand);
    }
    Ok(())
}
