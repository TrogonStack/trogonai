use std::num::NonZeroU32;

pub struct ColdBoot<'a> {
    pub memory_mib: NonZeroU32,
    pub kernel: &'a [u8],
    pub initrd: Initrd<'a>,
    pub arguments: &'a str,
}

pub enum Initrd<'a> {
    Raw(&'a [u8]),
    Gzip(&'a [u8]),
}
