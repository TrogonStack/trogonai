const _: () = assert!(
    usize::BITS >= u32::BITS,
    "rendering counts columns and rows in u32 and indexes them as usize"
);
