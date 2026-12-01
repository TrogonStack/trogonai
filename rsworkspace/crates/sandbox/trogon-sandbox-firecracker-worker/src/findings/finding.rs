use super::shape::Shape;

/// A lease spent its whole budget of CPU-seconds in one proof-of-work shape.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub lease: String,
    pub shape: Shape,
    /// CPU-seconds the lease had spent in the shape when the budget ran out.
    pub cpu_seconds: f64,
}
