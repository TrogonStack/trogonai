#[derive(Clone, Copy)]
pub(super) enum DeviceType {
    NonGatheringNonReorderingNoEarlyAck,
    NonGatheringNonReordering,
    NonGathering,
    Gathering,
}

#[derive(Clone, Copy)]
enum Allocation {
    Write,
    Read,
    ReadWrite,
}

impl Allocation {
    fn bits(self) -> u8 {
        match self {
            Self::Write => 1,
            Self::Read => 2,
            Self::ReadWrite => 3,
        }
    }
}

#[derive(Clone, Copy)]
enum Retention {
    Transient,
    NonTransient,
}

#[derive(Clone, Copy)]
enum WritePolicy {
    Through,
    Back,
}

impl WritePolicy {
    fn bits(self) -> u8 {
        match self {
            Self::Through => 0,
            Self::Back => 4,
        }
    }
}

#[derive(Clone, Copy)]
enum CachePolicy {
    NonCacheable,
    WriteThrough,
    WriteBack,
    Allocating {
        write_policy: WritePolicy,
        allocation: Allocation,
        retention: Retention,
    },
}

impl CachePolicy {
    fn decode(nibble: u8) -> Option<Self> {
        if nibble == 0 {
            return None;
        }
        if nibble == 4 {
            return Some(Self::NonCacheable);
        }
        let allocation = match nibble & 3 {
            0 => {
                return Some(if nibble & 4 == 0 {
                    Self::WriteThrough
                } else {
                    Self::WriteBack
                });
            }
            1 => Allocation::Write,
            2 => Allocation::Read,
            _ => Allocation::ReadWrite,
        };
        Some(Self::Allocating {
            write_policy: if nibble & 4 == 0 {
                WritePolicy::Through
            } else {
                WritePolicy::Back
            },
            allocation,
            retention: if nibble & 8 == 0 {
                Retention::Transient
            } else {
                Retention::NonTransient
            },
        })
    }

    fn encode(self) -> u8 {
        match self {
            Self::NonCacheable => 4,
            Self::WriteThrough => 8,
            Self::WriteBack => 12,
            Self::Allocating {
                write_policy,
                allocation,
                retention,
            } => {
                let transient = match retention {
                    Retention::Transient => 0,
                    Retention::NonTransient => 8,
                };
                transient | write_policy.bits() | allocation.bits()
            }
        }
    }
}

#[derive(Clone, Copy)]
enum MemoryType {
    Device(DeviceType),
    Normal { outer: CachePolicy, inner: CachePolicy },
}

#[derive(Clone, Copy)]
pub(super) enum Shareability {
    Non,
    Outer,
    Inner,
}

impl Shareability {
    pub fn decode(raw: u64) -> Self {
        match raw {
            0 => Self::Non,
            3 => Self::Inner,
            _ => Self::Outer,
        }
    }

    fn bits(self) -> u64 {
        match self {
            Self::Non => 0,
            Self::Outer => 2,
            Self::Inner => 3,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Attributes {
    memory: MemoryType,
    shareability: Shareability,
}

impl Attributes {
    pub fn decode(mair: u64, descriptor: u64) -> Self {
        let raw = (mair >> (((descriptor >> 2) & 7) * 8)) as u8;
        let memory = match (CachePolicy::decode(raw >> 4), CachePolicy::decode(raw & 15)) {
            (Some(outer), Some(inner)) => MemoryType::Normal { outer, inner },
            _ => {
                // Reserved MAIR selections map to allocated Device-nGnRnE without exposing absent XS/MTE features.
                let device = match raw {
                    4 => DeviceType::NonGatheringNonReordering,
                    8 => DeviceType::NonGathering,
                    12 => DeviceType::Gathering,
                    _ => DeviceType::NonGatheringNonReorderingNoEarlyAck,
                };
                MemoryType::Device(device)
            }
        };
        Self {
            memory,
            shareability: Shareability::decode((descriptor >> 8) & 3),
        }
    }

    pub fn device() -> Self {
        Self {
            memory: MemoryType::Device(DeviceType::NonGatheringNonReorderingNoEarlyAck),
            shareability: Shareability::Outer,
        }
    }

    fn non_cacheable() -> Self {
        Self {
            memory: MemoryType::Normal {
                outer: CachePolicy::NonCacheable,
                inner: CachePolicy::NonCacheable,
            },
            shareability: Shareability::Outer,
        }
    }

    pub fn instruction_default(cache: bool) -> Self {
        if !cache {
            return Self::non_cacheable();
        }
        let policy = CachePolicy::Allocating {
            write_policy: WritePolicy::Through,
            allocation: Allocation::Read,
            retention: Retention::NonTransient,
        };
        Self {
            memory: MemoryType::Normal {
                outer: policy,
                inner: policy,
            },
            shareability: Shareability::Outer,
        }
    }

    pub fn effective(self, instruction: bool, control: u64) -> Self {
        if (instruction && (self.is_device() || control & (1 << 12) == 0))
            || (!instruction && !self.is_device() && control & 4 == 0)
        {
            return Self::non_cacheable();
        }
        self
    }

    pub fn is_device(self) -> bool {
        matches!(self.memory, MemoryType::Device(_))
    }

    pub fn par(self) -> u64 {
        let raw = match self.memory {
            MemoryType::Device(device) => match device {
                DeviceType::NonGatheringNonReorderingNoEarlyAck => 0,
                DeviceType::NonGatheringNonReordering => 4,
                DeviceType::NonGathering => 8,
                DeviceType::Gathering => 12,
            },
            MemoryType::Normal { outer, inner } => outer.encode() << 4 | inner.encode(),
        };
        let shareability = if self.is_device() || raw == 0x44 {
            Shareability::Outer
        } else {
            self.shareability
        };
        (u64::from(raw) << 56) | (shareability.bits() << 7)
    }
}

#[cfg(test)]
mod tests {
    use super::Attributes;

    #[test]
    fn disabled_translation_fetch_defaults_follow_instruction_cache_control() {
        assert_eq!(Attributes::instruction_default(false).par(), 0x4400_0000_0000_0100);
        assert_eq!(Attributes::instruction_default(true).par(), 0xaa00_0000_0000_0100);
        assert_eq!(Attributes::device().par(), 0x100);
    }
}
