#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExceptionRetirementStatus {
    Available,
    MissingExport,
    WrongSignature,
    UnsupportedVersion,
    NoMachine,
    InvalidIndex,
    Malformed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExceptionRetirementObservation {
    status: ExceptionRetirementStatus,
    words: Option<[i64; 22]>,
}

impl ExceptionRetirementObservation {
    const fn refused(status: ExceptionRetirementStatus) -> Self {
        Self { status, words: None }
    }

    pub(crate) const fn missing_export() -> Self {
        Self::refused(ExceptionRetirementStatus::MissingExport)
    }

    pub(crate) const fn wrong_signature() -> Self {
        Self::refused(ExceptionRetirementStatus::WrongSignature)
    }

    pub(crate) fn header_refusal(word: i64) -> Option<Self> {
        use ExceptionRetirementStatus as Status;
        let [version, status, loss, depth, timer_depth, a, b, c] = word.to_le_bytes();
        let status = if version != 1 {
            Status::UnsupportedVersion
        } else if status != 0 {
            if [loss, depth, timer_depth, a, b, c] != [0; 6] {
                Status::Malformed
            } else {
                match status {
                    1 => Status::NoMachine,
                    2 => Status::UnsupportedVersion,
                    3 => Status::InvalidIndex,
                    _ => Status::Malformed,
                }
            }
        } else if loss & !31 != 0
            || depth > 8
            || timer_depth > depth
            || [a, b, c] != [0; 3]
            || (loss != 0 && (depth != 0 || timer_depth != 0))
        {
            Status::Malformed
        } else {
            return None;
        };
        Some(Self::refused(status))
    }

    pub(crate) fn decode(words: [i64; 22]) -> Self {
        Self::header_refusal(words[0]).unwrap_or(Self {
            status: ExceptionRetirementStatus::Available,
            words: Some(words),
        })
    }

    pub const fn status(&self) -> ExceptionRetirementStatus {
        self.status
    }

    pub const fn raw_words(&self) -> Option<&[i64; 22]> {
        self.words.as_ref()
    }
}
