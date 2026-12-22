//! VRChat animated-emoji 1024×1024 spritesheet generation.

use std::io::Cursor;

use image::codecs::gif::GifDecoder;
use image::imageops::FilterType;
use image::{AnimationDecoder, Frame, ImageDecoder, ImageError, ImageFormat, Limits, RgbaImage};

pub const MAX_GIF_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_GIF_FRAMES: usize = 256;
pub const MAX_GIF_DIMENSION: u32 = 2048;
pub const MAX_GIF_PIXELS: u64 = 2048 * 2048;
/// The most pixels all frames together may hold. Decoding keeps every frame
/// at four bytes a pixel, so this is what bounds the memory: 256 MB. A
/// 500 x 500 GIF can have all 256 frames and stay under it.
pub const MAX_GIF_TOTAL_PIXELS: u64 = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum SpriteSheetError {
    #[error("GIF exceeds maximum allowed size")]
    TooLarge,
    #[error("the GIF is damaged or not a GIF: {0}")]
    Decode(ImageError),
    #[error("GIF contains no frames")]
    NoFrames,
    #[error("GIF has too many frames")]
    TooManyFrames,
    #[error("GIF has invalid dimensions")]
    InvalidDimensions,
    #[error("GIF dimensions exceed maximum allowed size")]
    DimensionsTooLarge,
    #[error("GIF is too large once unpacked; use one with fewer frames or a smaller picture")]
    TooMuchData,
    #[error("PNG encoding failed: {0}")]
    Png(ImageError),
}

/// Unpacks every frame as it looks on screen. The file comes from whoever
/// made it, and one of a few hundred bytes can claim to be 65535 x 65535,
/// so each limit is checked before the memory it covers is taken.
fn unpack(bytes: &[u8]) -> Result<Vec<Frame>, SpriteSheetError> {
    let mut decoder = GifDecoder::new(Cursor::new(bytes)).map_err(SpriteSheetError::Decode)?;
    let (width, height) = decoder.dimensions();
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 {
        return Err(SpriteSheetError::InvalidDimensions);
    }
    if width > MAX_GIF_DIMENSION || height > MAX_GIF_DIMENSION || pixels > MAX_GIF_PIXELS {
        return Err(SpriteSheetError::DimensionsTooLarge);
    }
    // One frame can claim to be larger than the picture it is part of, and
    // costs its full size to unpack. Real ones aren't, so beyond the two
    // pictures drawing takes there is room for one more, and a little over.
    let mut limits = Limits::no_limits();
    limits.max_alloc = Some((pixels * 3 + 512 * 512) * 4);
    decoder.set_limits(limits).map_err(SpriteSheetError::Decode)?;

    let mut frames = Vec::new();
    for frame in decoder.into_frames() {
        let frame = frame.map_err(|error| match error {
            ImageError::Limits(_) => SpriteSheetError::DimensionsTooLarge,
            other => SpriteSheetError::Decode(other),
        })?;
        if frames.len() >= MAX_GIF_FRAMES {
            return Err(SpriteSheetError::TooManyFrames);
        }
        if (frames.len() as u64 + 1) * pixels > MAX_GIF_TOTAL_PIXELS {
            return Err(SpriteSheetError::TooMuchData);
        }
        frames.push(frame);
    }
    if frames.is_empty() {
        return Err(SpriteSheetError::NoFrames);
    }
    Ok(frames)
}

/// How long a frame is shown, in milliseconds.
fn shown_for(frame: &Frame) -> u32 {
    let (numerator, denominator) = frame.delay().numer_denom_ms();
    let delay = numerator / denominator.max(1);
    // Many GIFs give no delay, or one too short to be meant. Browsers show
    // those at a tenth of a second a frame.
    if delay <= 10 {
        100
    } else {
        delay
    }
}

pub struct VrcSpriteSheet {
    pub name: String,
    pub png: Vec<u8>,
    pub original_frames: usize,
    pub rendered_frames: usize,
    pub fps: f32,
    pub stride: u32,
    pub rendered_frame_bounds: (u32, u32, u32, u32),
}

impl VrcSpriteSheet {
    pub fn from_gif(name: &str, bytes: &[u8]) -> Result<Self, SpriteSheetError> {
        if bytes.len() > MAX_GIF_BYTES {
            return Err(SpriteSheetError::TooLarge);
        }
        let frames = unpack(bytes)?;
        let count = frames.len();
        let (width, height) = frames[0].buffer().dimensions();

        let scrunch = count > 64;
        let cells = if count > 16 {
            8
        } else if count > 4 {
            4
        } else if count > 1 {
            2
        } else {
            1
        };
        let stride = 1024 / cells;
        let (render_width, render_height) = if width > height {
            (
                stride,
                ((height as f32 / width as f32) * stride as f32).round() as u32,
            )
        } else if width < height {
            (
                ((width as f32 / height as f32) * stride as f32).round() as u32,
                stride,
            )
        } else {
            (stride, stride)
        };
        let offset_x = (stride - render_width) / 2;
        let offset_y = (stride - render_height) / 2;
        let rendered_frames = if scrunch { 64 } else { count };
        let total_time: u32 = frames.iter().map(shown_for).sum();
        let fps = 1000.0 * rendered_frames as f32 / total_time as f32;
        let mut sheet = RgbaImage::new(1024, 1024);

        for output_index in 0..rendered_frames {
            let input_index = if scrunch {
                ((output_index as f32 / 63.0) * (count - 1) as f32).round() as usize
            } else {
                output_index
            };
            let source = frames[input_index].buffer();
            let resized = image::imageops::resize(source, render_width, render_height, FilterType::Triangle);
            let output_x = (output_index as u32 % cells) * stride + offset_x;
            let output_y = (output_index as u32 / cells) * stride + offset_y;
            image::imageops::overlay(&mut sheet, &resized, output_x.into(), output_y.into());
        }

        let mut png = Cursor::new(Vec::new());
        sheet.write_to(&mut png, ImageFormat::Png).map_err(SpriteSheetError::Png)?;
        let file_name = name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("animated-emoji")
            .trim();
        let base_name = if file_name.to_ascii_lowercase().ends_with(".gif") {
            file_name[..file_name.len() - 4].to_string()
        } else {
            file_name.to_string()
        };
        Ok(Self {
            name: if base_name.is_empty() {
                "animated-emoji".into()
            } else {
                base_name
            },
            png: png.into_inner(),
            original_frames: count,
            rendered_frames,
            fps,
            stride,
            rendered_frame_bounds: (offset_x, offset_y, render_width, render_height),
        })
    }

    pub fn info(&self) -> String {
        format!(
            "{} ({}/{} frames, {:.1} fps)",
            self.name, self.rendered_frames, self.original_frames, self.fps
        )
    }

    pub fn file_name(&self) -> String {
        format!("{}.png", self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Rgba};

    fn animated(width: u32, height: u32, colours: &[[u8; 4]], delay_ms: u32) -> Vec<u8> {
        let mut gif = Vec::new();
        let mut encoder = GifEncoder::new(&mut gif);
        for colour in colours {
            let picture = RgbaImage::from_pixel(width, height, Rgba(*colour));
            encoder
                .encode_frame(Frame::from_parts(picture, 0, 0, Delay::from_numer_denom_ms(delay_ms, 1)))
                .unwrap();
        }
        drop(encoder);
        gif
    }

    /// The opening of a two-colour GIF, black and white.
    fn header(width: u16, height: u16) -> Vec<u8> {
        let mut gif = b"GIF89a".to_vec();
        gif.extend(width.to_le_bytes());
        gif.extend(height.to_le_bytes());
        gif.extend([0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
        gif
    }

    /// One frame at (`left`, 0), all `colour`, disposed of as `dispose` says.
    fn push_frame(gif: &mut Vec<u8>, left: u16, width: u16, height: u16, colour: u8, dispose: u8) {
        gif.extend([0x21, 0xf9, 4, dispose << 2, 5, 0, 0, 0]);
        gif.push(0x2c);
        gif.extend(left.to_le_bytes());
        gif.extend(0u16.to_le_bytes());
        gif.extend(width.to_le_bytes());
        gif.extend(height.to_le_bytes());
        // One pixel: clear (4), the colour, end (5), three bits each.
        let codes = 4u16 | u16::from(colour) << 3 | 5 << 6;
        gif.extend([0, 2, 2]);
        gif.extend(codes.to_le_bytes());
        gif.push(0);
    }

    fn made_from(gif: &[u8]) -> Result<VrcSpriteSheet, SpriteSheetError> {
        VrcSpriteSheet::from_gif("test.gif", gif)
    }

    #[test]
    fn creates_a_png_sprite_sheet_from_a_gif() {
        let gif = animated(2, 1, &[[255, 0, 0, 255], [0, 0, 255, 255]], 100);
        let sheet = made_from(&gif).unwrap();
        assert_eq!((sheet.original_frames, sheet.rendered_frames), (2, 2));
        assert_eq!(sheet.rendered_frame_bounds, (0, 128, 512, 256));
        assert_eq!(sheet.fps, 10.0);
        assert_eq!(sheet.file_name(), "test.png");
        let png = image::load_from_memory(&sheet.png).unwrap().to_rgba8();
        assert_eq!(png.dimensions(), (1024, 1024));
        assert_eq!(png.get_pixel(256, 256), &Rgba([255, 0, 0, 255]));
        assert_eq!(png.get_pixel(768, 256), &Rgba([0, 0, 255, 255]));
        assert_eq!(png.get_pixel(256, 10)[3], 0, "above the picture stays clear");
    }

    #[test]
    fn frames_without_a_usable_delay_count_as_a_tenth_of_a_second() {
        let gif = animated(1, 1, &[[1, 2, 3, 255], [4, 5, 6, 255]], 0);
        assert_eq!(made_from(&gif).unwrap().fps, 10.0);
    }

    #[test]
    fn a_long_gif_is_thinned_to_sixty_four_frames() {
        let gif = animated(1, 1, &[[9, 9, 9, 255]; 100], 50);
        let sheet = made_from(&gif).unwrap();
        assert_eq!((sheet.original_frames, sheet.rendered_frames), (100, 64));
    }

    /// Most GIFs only store what changed, and say what becomes of it after.
    #[test]
    fn frames_that_store_only_what_changed_are_drawn_in_full() {
        const KEEP: u8 = 1;
        const CLEAR: u8 = 2;
        const PUT_BACK: u8 = 3;
        let (black, white, clear) = ([0, 0, 0, 255], [255, 255, 255, 255], [0, 0, 0, 0]);
        for (dispose, right) in [(KEEP, white), (CLEAR, clear), (PUT_BACK, clear)] {
            let mut gif = header(2, 1);
            push_frame(&mut gif, 0, 1, 1, 0, KEEP);
            push_frame(&mut gif, 1, 1, 1, 1, dispose);
            push_frame(&mut gif, 0, 1, 1, 0, KEEP);
            gif.push(0x3b);
            let frames = unpack(&gif).unwrap();
            let seen = |frame: usize| [frames[frame].buffer().get_pixel(0, 0).0, frames[frame].buffer().get_pixel(1, 0).0];
            assert_eq!(seen(0), [black, clear]);
            assert_eq!(seen(1), [black, white]);
            assert_eq!(seen(2), [black, right], "disposal {dispose}");
        }
    }

    /// Under 200 bytes that would unpack to gigabytes.
    #[test]
    fn an_oversized_picture_is_refused() {
        for size in [(8000, 8000), (65535, 1)] {
            let mut gif = header(size.0, size.1);
            push_frame(&mut gif, 0, 1, 1, 0, 1);
            gif.push(0x3b);
            assert!(matches!(made_from(&gif), Err(SpriteSheetError::DimensionsTooLarge)));
        }
        // The picture is small, and one frame in it claims not to be.
        for side in [2048, 65535] {
            let mut gif = header(4, 4);
            push_frame(&mut gif, 0, side, side, 0, 1);
            assert!(matches!(made_from(&gif), Err(SpriteSheetError::DimensionsTooLarge)));
        }
        let mut gif = header(0, 4);
        push_frame(&mut gif, 0, 1, 1, 0, 1);
        assert!(matches!(made_from(&gif), Err(SpriteSheetError::InvalidDimensions)));
    }

    #[test]
    fn allowed_sizes_still_add_up_to_a_limit() {
        let mut gif = header(2048, 2048);
        for _ in 0..17 {
            push_frame(&mut gif, 0, 1, 1, 0, 1);
        }
        gif.push(0x3b);
        assert!(matches!(made_from(&gif), Err(SpriteSheetError::TooMuchData)));

        let mut gif = header(2, 2);
        for _ in 0..=MAX_GIF_FRAMES {
            push_frame(&mut gif, 0, 1, 1, 0, 1);
        }
        gif.push(0x3b);
        assert!(matches!(made_from(&gif), Err(SpriteSheetError::TooManyFrames)));
    }

    /// Damaged files must be refused, never panic.
    #[test]
    fn damaged_files_never_panic() {
        assert!(matches!(made_from(b"not a gif"), Err(SpriteSheetError::Decode(_))));
        let mut small = header(8, 8);
        for dispose in 1..=3 {
            push_frame(&mut small, dispose.into(), 1, 1, 1, dispose);
        }
        small.push(0x3b);
        let real = animated(8, 8, &[[1, 2, 3, 255], [200, 100, 50, 255]], 80);
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as usize
        };
        for round in 0..20_000 {
            let mut gif = if round % 4 == 0 { real.clone() } else { small.clone() };
            for _ in 0..1 + next() % 4 {
                let at = 6 + next() % (gif.len() - 6);
                gif[at] = next() as u8;
            }
            if next() % 5 == 0 {
                gif.truncate(next() % gif.len());
            }
            let _ = unpack(&gif);
        }
    }
}
