/// Where a reactor step can stop under test fault injection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FaultPoint {
    /// A step read the first of the records it decides from, before it reads the next one.
    Read,
    /// The lane was read and the step decided, before the command is recorded.
    Observed,
    /// The command is recorded, before the reactor runs it.
    Issued,
    /// The command started its effect, before the effect is written.
    Began,
    /// A step found a command another attempt recorded, before it takes the command over.
    Resumed,
    /// The command ran, before the reactor records its outcome.
    Ran,
}
