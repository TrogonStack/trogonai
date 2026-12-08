//! Profile image stages explicitly without running an assertion-free benchmark in tests.

#![allow(clippy::expect_used)]

use std::io::Cursor;
use std::time::Instant;

use image::{ImageBuffer, ImageFormat, Rgb, RgbImage};

fn main() {
    let smoke = std::env::args().any(|argument| argument == "--smoke");
    let (source_size, target_size) = if smoke { (90, 80) } else { (9_000, 8_000) };
    let mut state: u32 = 0x9E37_79B9;
    let mut next_byte = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        (state & 0xFF) as u8
    };
    let image: RgbImage = ImageBuffer::from_fn(source_size, source_size, |_, _| {
        Rgb([next_byte(), next_byte(), next_byte()])
    });
    let mut bytes = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Jpeg)
        .expect("encoding a noisy JPEG");
    drop(image);

    let started = Instant::now();
    let decoded = image::ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .expect("a guessed format")
        .decode()
        .expect("a decoded image");
    let decode_elapsed = started.elapsed();

    let started = Instant::now();
    let resized = decoded.thumbnail_exact(target_size, target_size);
    let resize_elapsed = started.elapsed();

    let started = Instant::now();
    let mut encoded = Vec::new();
    resized
        .write_to(&mut Cursor::new(&mut encoded), ImageFormat::Jpeg)
        .expect("a re-encoded JPEG");
    let encode_elapsed = started.elapsed();

    eprintln!(
        "noisy {source_size}x{source_size}->{target_size}x{target_size} JPEG stages: \
         decode {decode_elapsed:?}, resize {resize_elapsed:?}, encode {encode_elapsed:?}, \
         encoded size {} bytes",
        encoded.len(),
    );
}
