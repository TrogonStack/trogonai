/// The characters that make a command line do more than run one program.
///
/// A tool that intercepts `a && b` would run `a` and silently drop `b`, so anything that
/// composes goes to the shell instead.
pub(super) const COMPOSING_CHARACTERS: [char; 4] = ['|', ';', '&', '\n'];
