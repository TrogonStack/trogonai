/// A typed capability a bound key must support. The baseline is envelope
/// wrapping; a later need adds a typed optional capability rather than
/// widening the baseline into a provider-shaped interface (ADR#0030).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyCapability {
    EnvelopeWrapping,
}
