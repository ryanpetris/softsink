use std::io;

use turbojpeg::{Decompressor, Subsamp, YuvImage, yuv_pixels_len};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PixelFormat {
    Mjpeg,
    Yuyv,
    Nv12,
}

impl PixelFormat {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mjpeg => "MJPEG",
            Self::Yuyv => "YUYV",
            Self::Nv12 => "NV12",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub kr: f32,
    pub kb: f32,
    pub full_range: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LayoutKind {
    Planar,
    Nv12,
    Yuyv,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub kind: LayoutKind,
    pub planes: [Option<Plane>; 3],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Plane {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub channels: u32,
    pub offset: usize,
}

impl Plane {
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    fn end(self) -> usize {
        self.offset
            + self.stride as usize * (self.height - 1) as usize
            + self.width as usize * self.channels as usize
    }
}

impl Layout {
    pub fn raw(pixel: PixelFormat, width: u32, height: u32, stride: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let (kind, planes) = match pixel {
            PixelFormat::Yuyv => (
                LayoutKind::Yuyv,
                [
                    Some(Plane {
                        width: width.div_ceil(2),
                        height,
                        stride,
                        channels: 4,
                        offset: 0,
                    }),
                    None,
                    None,
                ],
            ),
            PixelFormat::Nv12 => (
                LayoutKind::Nv12,
                [
                    Some(Plane {
                        width,
                        height,
                        stride,
                        channels: 1,
                        offset: 0,
                    }),
                    Some(Plane {
                        width: width.div_ceil(2),
                        height: height.div_ceil(2),
                        stride,
                        channels: 2,
                        offset: stride as usize * height as usize,
                    }),
                    None,
                ],
            ),
            PixelFormat::Mjpeg => return None,
        };
        Some(Self { kind, planes })
    }

    /// Whether a raw buffer of `len` bytes holds every plane. macOS
    /// receives frames already split into planes, so it never checks one.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn fits(self, len: usize) -> bool {
        self.planes
            .into_iter()
            .flatten()
            .all(|plane| plane.stride >= plane.width * plane.channels && plane.end() <= len)
    }
}

pub fn decode_jpeg(
    decoder: &mut Decompressor,
    jpeg: &[u8],
    bytes: &mut Vec<u8>,
    width: u32,
    height: u32,
) -> io::Result<Layout> {
    let header = decoder.read_header(jpeg).map_err(io::Error::other)?;
    if header.subsamp == Subsamp::Gray {
        return Err(io::Error::other("MJPEG frame has no chroma planes"));
    }
    if (header.width, header.height) != (width as usize, height as usize) {
        return Err(io::Error::other(format!(
            "MJPEG frame is {}x{}, expected {width}x{height}",
            header.width, header.height
        )));
    }
    let len =
        yuv_pixels_len(header.width, 4, header.height, header.subsamp).map_err(io::Error::other)?;
    bytes.resize(len, 0);
    let image = YuvImage {
        pixels: bytes.as_mut_slice(),
        width: header.width,
        height: header.height,
        align: 4,
        subsamp: header.subsamp,
    };
    let y = Plane {
        width,
        height,
        stride: image.y_width() as u32,
        channels: 1,
        offset: 0,
    };
    let u = Plane {
        width: image.width.div_ceil(image.subsamp.width()) as u32,
        height: image.uv_height() as u32,
        stride: image.uv_width() as u32,
        channels: 1,
        offset: image.y_width() * image.y_height(),
    };
    let v = Plane {
        offset: u.offset + image.uv_width() * image.uv_height(),
        ..u
    };
    decoder
        .decompress_to_yuv(jpeg, image)
        .map_err(io::Error::other)?;
    Ok(Layout {
        kind: LayoutKind::Planar,
        planes: [Some(y), Some(u), Some(v)],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_jpeg_keeps_the_decoder_error_and_the_next_frame_decodes() {
        let jpeg = turbojpeg::compress(
            turbojpeg::Image {
                pixels: &[128; 16 * 16 * 3][..],
                width: 16,
                height: 16,
                pitch: 16 * 3,
                format: turbojpeg::PixelFormat::RGB,
            },
            90,
            Subsamp::Sub2x2,
        )
        .unwrap();
        let mut decoder = Decompressor::new().unwrap();
        let mut bytes = Vec::new();
        let truncated = &jpeg[..jpeg.len() - 2];
        assert!(decoder.read_header(truncated).is_ok());
        let Err(error) = decode_jpeg(&mut decoder, truncated, &mut bytes, 16, 16) else {
            panic!("JPEG without its end marker decoded successfully");
        };
        assert!(error.get_ref().unwrap().is::<turbojpeg::Error>());
        assert!(decode_jpeg(&mut decoder, &jpeg, &mut bytes, 16, 16).is_ok());
    }
}
