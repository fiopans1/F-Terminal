//! Native image decoders for Agent IDE image preview tabs.
//!
//! Supports PNG (via the existing `png` crate), BMP, ICO, TGA, PPM/PGM, QOI,
//! GIF (LZW), baseline JPEG (SOF0), basic SVG rasterization, and WebP header
//! metadata inspection — all without adding extra external crates.

use std::fs;
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};

const MAX_IMAGE_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_IMAGE_DIM: u32 = 8192;

#[derive(Clone, Debug)]
pub struct DecodedImage {
    pub format_label: String,
    pub width: u32,
    pub height: u32,
    pub file_bytes: u64,
    /// Tightly packed RGBA8 pixel data (`width * height * 4`), or `None` when
    /// only metadata could be extracted (e.g. WebP / progressive JPEG fallback).
    pub rgba: Option<Arc<[u8]>>,
    pub note: Option<String>,
}

pub fn is_image_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png"
            | "bmp"
            | "ico"
            | "gif"
            | "tga"
            | "ppm"
            | "pgm"
            | "qoi"
            | "jpg"
            | "jpeg"
            | "webp"
            | "svg"
    )
}

pub fn decode_image_file(path: &Path) -> Result<DecodedImage> {
    let meta = fs::metadata(path).with_context(|| format!("failed to stat {}", path.display()))?;
    let file_bytes = meta.len();
    if file_bytes > MAX_IMAGE_FILE_BYTES {
        bail!("image file exceeds 64 MB preview limit ({file_bytes} bytes)");
    }
    let bytes = fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    decode_image_bytes(path, &bytes)
}

pub fn decode_image_bytes(path: &Path, bytes: &[u8]) -> Result<DecodedImage> {
    let file_bytes = bytes.len() as u64;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    // Magic-byte sniffing first, falling back to extension.
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let (w, h, rgba) = decode_png(bytes)?;
        return Ok(DecodedImage {
            format_label: "PNG".to_owned(),
            width: w,
            height: h,
            file_bytes,
            rgba: Some(Arc::from(rgba)),
            note: None,
        });
    }
    if bytes.starts_with(b"BM") && bytes.len() >= 54 {
        let (w, h, rgba) = decode_bmp(bytes)?;
        return Ok(DecodedImage {
            format_label: "BMP".to_owned(),
            width: w,
            height: h,
            file_bytes,
            rgba: Some(Arc::from(rgba)),
            note: None,
        });
    }
    if bytes.starts_with(b"qoif") && bytes.len() >= 14 {
        let (w, h, rgba) = decode_qoi(bytes)?;
        return Ok(DecodedImage {
            format_label: "QOI".to_owned(),
            width: w,
            height: h,
            file_bytes,
            rgba: Some(Arc::from(rgba)),
            note: None,
        });
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let (w, h, rgba) = decode_gif(bytes)?;
        return Ok(DecodedImage {
            format_label: "GIF".to_owned(),
            width: w,
            height: h,
            file_bytes,
            rgba: Some(Arc::from(rgba)),
            note: None,
        });
    }
    if (bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) || ext == "ico")
        && let Ok((w, h, rgba)) = decode_ico(bytes)
    {
        return Ok(DecodedImage {
            format_label: "ICO".to_owned(),
            width: w,
            height: h,
            file_bytes,
            rgba: Some(Arc::from(rgba)),
            note: None,
        });
    }
    if bytes.starts_with(&[0xFF, 0xD8]) || matches!(ext.as_str(), "jpg" | "jpeg") {
        return Ok(decode_jpeg_or_metadata(bytes, file_bytes));
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Ok(inspect_webp_metadata(bytes, file_bytes));
    }
    if ext == "svg" || looks_like_svg(bytes) {
        return Ok(decode_svg_basic(bytes, file_bytes));
    }
    if matches!(ext.as_str(), "ppm" | "pgm")
        || bytes.starts_with(b"P6")
        || bytes.starts_with(b"P5")
        || bytes.starts_with(b"P3")
    {
        let (w, h, rgba) = decode_netpbm(bytes)?;
        return Ok(DecodedImage {
            format_label: "Netpbm".to_owned(),
            width: w,
            height: h,
            file_bytes,
            rgba: Some(Arc::from(rgba)),
            note: None,
        });
    }
    if ext == "tga" {
        let (w, h, rgba) = decode_tga(bytes)?;
        return Ok(DecodedImage {
            format_label: "TGA".to_owned(),
            width: w,
            height: h,
            file_bytes,
            rgba: Some(Arc::from(rgba)),
            note: None,
        });
    }

    bail!("unsupported image format")
}

fn validate_dims(w: u32, h: u32) -> Result<()> {
    if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        bail!("image dimensions {w}x{h} outside supported range (1..={MAX_IMAGE_DIM})");
    }
    Ok(())
}

fn decode_png(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().context("invalid PNG header")?;
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
    let info = reader.next_frame(&mut buf).context("invalid PNG frame")?;
    let w = info.width;
    let h = info.height;
    validate_dims(w, h)?;
    let raw = &buf[..info.buffer_size()];
    let pixel_count = (w as usize) * (h as usize);
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(raw),
        png::ColorType::Rgb => {
            for px in raw.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw.as_chunks::<2>().0 {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in raw {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => bail!("unexpected indexed PNG after EXPAND"),
    }
    Ok((w, h, rgba))
}

fn decode_bmp(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    if bytes.len() < 54 || &bytes[0..2] != b"BM" {
        bail!("invalid BMP header");
    }
    let data_offset = u32::from_le_bytes(bytes[10..14].try_into()?) as usize;
    let width = i32::from_le_bytes(bytes[18..22].try_into()?);
    let height_raw = i32::from_le_bytes(bytes[22..26].try_into()?);
    let bpp = u16::from_le_bytes(bytes[28..30].try_into()?);
    let compression = u32::from_le_bytes(bytes[30..34].try_into()?);
    if width <= 0 || height_raw == 0 {
        bail!("invalid BMP dimensions");
    }
    if compression != 0 && compression != 3 {
        bail!("compressed BMP (mode {compression}) is not supported");
    }
    let top_down = height_raw < 0;
    let w = width as u32;
    let h = height_raw.unsigned_abs();
    validate_dims(w, h)?;

    let bytes_per_pixel = match bpp {
        24 => 3usize,
        32 => 4usize,
        _ => bail!("unsupported BMP bit depth: {bpp}"),
    };
    let row_stride = ((w as usize) * bytes_per_pixel).div_ceil(4) * 4;
    if data_offset + row_stride * (h as usize) > bytes.len() {
        bail!("truncated BMP pixel data");
    }
    let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    for y in 0..(h as usize) {
        let src_y = if top_down { y } else { (h as usize) - 1 - y };
        let src_row = &bytes[data_offset + src_y * row_stride..];
        for x in 0..(w as usize) {
            let s = x * bytes_per_pixel;
            let d = (y * (w as usize) + x) * 4;
            rgba[d] = src_row[s + 2];
            rgba[d + 1] = src_row[s + 1];
            rgba[d + 2] = src_row[s];
            rgba[d + 3] = if bytes_per_pixel == 4 {
                src_row[s + 3]
            } else {
                255
            };
        }
    }
    Ok((w, h, rgba))
}

fn decode_ico(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    if bytes.len() < 6 {
        bail!("truncated ICO");
    }
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    if count == 0 || bytes.len() < 6 + count * 16 {
        bail!("invalid ICO directory");
    }
    let mut best: Option<(u32, usize, usize)> = None;
    for i in 0..count {
        let off = 6 + i * 16;
        let w = if bytes[off] == 0 {
            256
        } else {
            bytes[off] as u32
        };
        let h = if bytes[off + 1] == 0 {
            256
        } else {
            bytes[off + 1] as u32
        };
        let size = u32::from_le_bytes(bytes[off + 8..off + 12].try_into()?) as usize;
        let img_off = u32::from_le_bytes(bytes[off + 12..off + 16].try_into()?) as usize;
        if img_off + size <= bytes.len() {
            let area = w * h;
            if best.is_none_or(|(best_area, _, _)| area > best_area) {
                best = Some((area, img_off, size));
            }
        }
    }
    let Some((_, img_off, size)) = best else {
        bail!("no valid ICO image entries");
    };
    let slice = &bytes[img_off..img_off + size];
    if slice.starts_with(b"\x89PNG\r\n\x1a\n") {
        return decode_png(slice);
    }
    // DIB-based ICO entry (BITMAPINFOHEADER with double height for XOR+AND masks).
    if slice.len() >= 40 {
        let header_size = u32::from_le_bytes(slice[0..4].try_into()?) as usize;
        let w = i32::from_le_bytes(slice[4..8].try_into()?).unsigned_abs();
        let h_double = i32::from_le_bytes(slice[8..12].try_into()?).unsigned_abs();
        let h = h_double / 2;
        let bpp = u16::from_le_bytes([slice[14], slice[15]]);
        validate_dims(w, h)?;
        if bpp == 32 && header_size + (w as usize) * (h as usize) * 4 <= slice.len() {
            let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
            for y in 0..(h as usize) {
                let src_y = (h as usize) - 1 - y;
                for x in 0..(w as usize) {
                    let s = header_size + (src_y * (w as usize) + x) * 4;
                    let d = (y * (w as usize) + x) * 4;
                    rgba[d] = slice[s + 2];
                    rgba[d + 1] = slice[s + 1];
                    rgba[d + 2] = slice[s];
                    rgba[d + 3] = slice[s + 3];
                }
            }
            return Ok((w, h, rgba));
        }
    }
    bail!("unsupported ICO entry format")
}

fn decode_qoi(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    if bytes.len() < 22 || &bytes[0..4] != b"qoif" {
        bail!("invalid QOI header");
    }
    let w = u32::from_be_bytes(bytes[4..8].try_into()?);
    let h = u32::from_be_bytes(bytes[8..12].try_into()?);
    validate_dims(w, h)?;
    let pixel_count = (w as usize) * (h as usize);
    let mut out = vec![0u8; pixel_count * 4];
    let mut index = [[0u8; 4]; 64];
    let mut px = [0u8, 0u8, 0u8, 255u8];
    let mut p = 14usize;
    let end = bytes.len().saturating_sub(8);
    let mut run = 0usize;

    for i in 0..pixel_count {
        if run > 0 {
            run -= 1;
        } else if p < end {
            let b1 = bytes[p];
            p += 1;
            if b1 == 0xFE && p + 3 <= end {
                px[0] = bytes[p];
                px[1] = bytes[p + 1];
                px[2] = bytes[p + 2];
                p += 3;
            } else if b1 == 0xFF && p + 4 <= end {
                px = [bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]];
                p += 4;
            } else {
                match b1 & 0xC0 {
                    0x00 => px = index[(b1 & 0x3F) as usize],
                    0x40 => {
                        px[0] = px[0].wrapping_add(((b1 >> 4) & 0x03).wrapping_sub(2));
                        px[1] = px[1].wrapping_add(((b1 >> 2) & 0x03).wrapping_sub(2));
                        px[2] = px[2].wrapping_add((b1 & 0x03).wrapping_sub(2));
                    }
                    0x80 if p < end => {
                        let b2 = bytes[p];
                        p += 1;
                        let vg = (b1 & 0x3F).wrapping_sub(32);
                        px[0] =
                            px[0].wrapping_add(vg.wrapping_sub(8).wrapping_add((b2 >> 4) & 0x0F));
                        px[1] = px[1].wrapping_add(vg);
                        px[2] = px[2].wrapping_add(vg.wrapping_sub(8).wrapping_add(b2 & 0x0F));
                    }
                    0xC0 => {
                        run = (b1 & 0x3F) as usize;
                    }
                    _ => {}
                }
            }
            let hash = ((px[0] as usize) * 3
                + (px[1] as usize) * 5
                + (px[2] as usize) * 7
                + (px[3] as usize) * 11)
                % 64;
            index[hash] = px;
        }
        let d = i * 4;
        out[d..d + 4].copy_from_slice(&px);
    }
    Ok((w, h, out))
}

fn decode_tga(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    if bytes.len() < 18 {
        bail!("truncated TGA");
    }
    let id_len = bytes[0] as usize;
    let color_map_type = bytes[1];
    let image_type = bytes[2];
    let cm_len = u16::from_le_bytes([bytes[5], bytes[6]]) as usize;
    let cm_bits = bytes[7] as usize;
    let w = u16::from_le_bytes([bytes[12], bytes[13]]) as u32;
    let h = u16::from_le_bytes([bytes[14], bytes[15]]) as u32;
    let bpp = bytes[16] as usize;
    let desc = bytes[17];
    validate_dims(w, h)?;
    if color_map_type != 0 {
        bail!("color-mapped TGA is not supported");
    }
    let channels = match bpp {
        8 | 24 | 32 => bpp / 8,
        _ => bail!("unsupported TGA bit depth {bpp}"),
    };
    let mut pos = 18 + id_len + cm_len * cm_bits.div_ceil(8);
    let total = (w as usize) * (h as usize);
    let mut raw = Vec::with_capacity(total * 4);
    let read_px = |slice: &[u8]| -> [u8; 4] {
        match channels {
            1 => [slice[0], slice[0], slice[0], 255],
            3 => [slice[2], slice[1], slice[0], 255],
            4 => [slice[2], slice[1], slice[0], slice[3]],
            _ => [0, 0, 0, 255],
        }
    };
    match image_type {
        2 | 3 => {
            if pos + total * channels > bytes.len() {
                bail!("truncated TGA pixel data");
            }
            for _ in 0..total {
                raw.extend_from_slice(&read_px(&bytes[pos..pos + channels]));
                pos += channels;
            }
        }
        10 | 11 => {
            while raw.len() < total * 4 && pos < bytes.len() {
                let header = bytes[pos];
                pos += 1;
                let count = ((header & 0x7F) as usize) + 1;
                if header & 0x80 != 0 {
                    if pos + channels > bytes.len() {
                        break;
                    }
                    let px = read_px(&bytes[pos..pos + channels]);
                    pos += channels;
                    for _ in 0..count {
                        if raw.len() >= total * 4 {
                            break;
                        }
                        raw.extend_from_slice(&px);
                    }
                } else {
                    for _ in 0..count {
                        if raw.len() >= total * 4 || pos + channels > bytes.len() {
                            break;
                        }
                        raw.extend_from_slice(&read_px(&bytes[pos..pos + channels]));
                        pos += channels;
                    }
                }
            }
            raw.resize(total * 4, 255);
        }
        _ => bail!("unsupported TGA image type {image_type}"),
    }
    let top_origin = (desc & 0x20) != 0;
    if !top_origin {
        let stride = (w as usize) * 4;
        for y in 0..(h as usize / 2) {
            let opp = (h as usize) - 1 - y;
            let (left, right) = raw.split_at_mut(opp * stride);
            left[y * stride..(y + 1) * stride].swap_with_slice(&mut right[..stride]);
        }
    }
    Ok((w, h, raw))
}

fn decode_netpbm(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let mut pos = 0usize;
    let next_token = |data: &[u8], pos: &mut usize| -> Option<String> {
        while *pos < data.len() {
            if data[*pos] == b'#' {
                while *pos < data.len() && data[*pos] != b'\n' {
                    *pos += 1;
                }
            } else if data[*pos].is_ascii_whitespace() {
                *pos += 1;
            } else {
                break;
            }
        }
        if *pos >= data.len() {
            return None;
        }
        let start = *pos;
        while *pos < data.len() && !data[*pos].is_ascii_whitespace() && data[*pos] != b'#' {
            *pos += 1;
        }
        Some(String::from_utf8_lossy(&data[start..*pos]).into_owned())
    };
    let magic = next_token(bytes, &mut pos).context("empty Netpbm")?;
    let w: u32 = next_token(bytes, &mut pos)
        .context("missing width")?
        .parse()?;
    let h: u32 = next_token(bytes, &mut pos)
        .context("missing height")?
        .parse()?;
    let maxval: u32 = next_token(bytes, &mut pos)
        .context("missing maxval")?
        .parse()?;
    validate_dims(w, h)?;
    if maxval == 0 || maxval > 255 {
        bail!("unsupported Netpbm maxval {maxval}");
    }
    // Skip single whitespace delimiter before binary payload.
    if pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    let scale = |v: u8| ((v as u32 * 255) / maxval) as u8;
    let count = (w as usize) * (h as usize);
    let mut rgba = Vec::with_capacity(count * 4);
    match magic.as_str() {
        "P6" => {
            if pos + count * 3 > bytes.len() {
                bail!("truncated P6 payload");
            }
            for px in bytes[pos..pos + count * 3].as_chunks::<3>().0 {
                rgba.extend_from_slice(&[scale(px[0]), scale(px[1]), scale(px[2]), 255]);
            }
        }
        "P5" => {
            if pos + count > bytes.len() {
                bail!("truncated P5 payload");
            }
            for &g in &bytes[pos..pos + count] {
                let s = scale(g);
                rgba.extend_from_slice(&[s, s, s, 255]);
            }
        }
        "P3" => {
            for _ in 0..count {
                let r: u8 = next_token(bytes, &mut pos)
                    .unwrap_or_default()
                    .parse()
                    .unwrap_or(0);
                let g: u8 = next_token(bytes, &mut pos)
                    .unwrap_or_default()
                    .parse()
                    .unwrap_or(0);
                let b: u8 = next_token(bytes, &mut pos)
                    .unwrap_or_default()
                    .parse()
                    .unwrap_or(0);
                rgba.extend_from_slice(&[scale(r), scale(g), scale(b), 255]);
            }
        }
        _ => bail!("unsupported Netpbm magic {magic}"),
    }
    Ok((w, h, rgba))
}

fn decode_gif(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    if bytes.len() < 14 {
        bail!("truncated GIF");
    }
    let screen_w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
    let screen_h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
    validate_dims(screen_w, screen_h)?;
    let packed = bytes[10];
    let mut pos = 13usize;
    let global_ct = if packed & 0x80 != 0 {
        let entries = 1usize << ((packed & 0x07) + 1);
        let end = pos + entries * 3;
        if end > bytes.len() {
            bail!("truncated GIF global palette");
        }
        let slice = &bytes[pos..end];
        pos = end;
        Some(slice)
    } else {
        None
    };

    let mut transparent_idx: Option<u8> = None;
    while pos < bytes.len() {
        match bytes[pos] {
            0x21 => {
                // Extension block
                pos += 1;
                if pos >= bytes.len() {
                    break;
                }
                let label = bytes[pos];
                pos += 1;
                if label == 0xF9 && pos + 5 <= bytes.len() && bytes[pos] == 4 {
                    let gce_packed = bytes[pos + 1];
                    if gce_packed & 0x01 != 0 {
                        transparent_idx = Some(bytes[pos + 4]);
                    }
                }
                while pos < bytes.len() {
                    let sub_len = bytes[pos] as usize;
                    pos += 1;
                    if sub_len == 0 {
                        break;
                    }
                    pos = (pos + sub_len).min(bytes.len());
                }
            }
            0x2C => {
                // First Image Descriptor
                if pos + 10 > bytes.len() {
                    bail!("truncated GIF image descriptor");
                }
                let left = u16::from_le_bytes([bytes[pos + 1], bytes[pos + 2]]) as usize;
                let top = u16::from_le_bytes([bytes[pos + 3], bytes[pos + 4]]) as usize;
                let fw = u16::from_le_bytes([bytes[pos + 5], bytes[pos + 6]]) as usize;
                let fh = u16::from_le_bytes([bytes[pos + 7], bytes[pos + 8]]) as usize;
                let ipacked = bytes[pos + 9];
                let interlaced = (ipacked & 0x40) != 0;
                pos += 10;
                let local_ct = if ipacked & 0x80 != 0 {
                    let entries = 1usize << ((ipacked & 0x07) + 1);
                    let end = pos + entries * 3;
                    if end > bytes.len() {
                        bail!("truncated GIF local palette");
                    }
                    let slice = &bytes[pos..end];
                    pos = end;
                    Some(slice)
                } else {
                    None
                };
                let palette = local_ct.or(global_ct).context("GIF missing color table")?;
                if pos >= bytes.len() {
                    bail!("truncated GIF LZW stream");
                }
                let min_code_size = bytes[pos];
                pos += 1;
                let mut lzw_data = Vec::new();
                while pos < bytes.len() {
                    let sub_len = bytes[pos] as usize;
                    pos += 1;
                    if sub_len == 0 {
                        break;
                    }
                    let end = (pos + sub_len).min(bytes.len());
                    lzw_data.extend_from_slice(&bytes[pos..end]);
                    pos = end;
                }
                let indices = gif_lzw_decode(min_code_size, &lzw_data, fw * fh)?;
                let mut rgba = vec![0u8; (screen_w as usize) * (screen_h as usize) * 4];
                let row_order: Vec<usize> = if interlaced {
                    let mut order = Vec::with_capacity(fh);
                    for &(start, step) in &[(0usize, 8usize), (4, 8), (2, 4), (1, 2)] {
                        let mut y = start;
                        while y < fh {
                            order.push(y);
                            y += step;
                        }
                    }
                    order
                } else {
                    (0..fh).collect()
                };
                for (src_row, &dest_rel_y) in row_order.iter().enumerate() {
                    let dy = top + dest_rel_y;
                    if dy >= screen_h as usize {
                        continue;
                    }
                    for x in 0..fw {
                        let dx = left + x;
                        if dx >= screen_w as usize {
                            continue;
                        }
                        let Some(&color_idx) = indices.get(src_row * fw + x) else {
                            continue;
                        };
                        if transparent_idx == Some(color_idx) {
                            continue;
                        }
                        let p_off = (color_idx as usize) * 3;
                        if p_off + 2 < palette.len() {
                            let d = (dy * (screen_w as usize) + dx) * 4;
                            rgba[d] = palette[p_off];
                            rgba[d + 1] = palette[p_off + 1];
                            rgba[d + 2] = palette[p_off + 2];
                            rgba[d + 3] = 255;
                        }
                    }
                }
                return Ok((screen_w, screen_h, rgba));
            }
            0x3B => break,
            _ => pos += 1,
        }
    }
    bail!("GIF contains no image frames")
}

fn gif_lzw_decode(min_code_size: u8, data: &[u8], expected: usize) -> Result<Vec<u8>> {
    if !(2..=8).contains(&min_code_size) {
        bail!("invalid GIF LZW min code size {min_code_size}");
    }
    let clear_code = 1u16 << min_code_size;
    let eoi_code = clear_code + 1;
    let mut code_size = min_code_size + 1;
    let mut next_code = eoi_code + 1;
    let mut dict: Vec<Vec<u8>> = (0..clear_code).map(|i| vec![i as u8]).collect();
    dict.push(Vec::new()); // clear
    dict.push(Vec::new()); // eoi

    let mut out = Vec::with_capacity(expected);
    let mut bit_pos = 0usize;
    let read_code = |bit_pos: &mut usize, size: u8| -> Option<u16> {
        let mut val = 0u16;
        for b in 0..size {
            let byte_idx = (*bit_pos) / 8;
            let bit_idx = (*bit_pos) % 8;
            if byte_idx >= data.len() {
                return None;
            }
            if (data[byte_idx] >> bit_idx) & 1 != 0 {
                val |= 1 << b;
            }
            *bit_pos += 1;
        }
        Some(val)
    };

    let mut prev: Option<Vec<u8>> = None;
    while out.len() < expected {
        let Some(code) = read_code(&mut bit_pos, code_size) else {
            break;
        };
        if code == clear_code {
            dict.truncate((eoi_code + 1) as usize);
            code_size = min_code_size + 1;
            next_code = eoi_code + 1;
            prev = None;
            continue;
        }
        if code == eoi_code {
            break;
        }
        let entry = if (code as usize) < dict.len() {
            dict[code as usize].clone()
        } else if code == next_code
            && let Some(ref p) = prev
        {
            let mut e = p.clone();
            if let Some(&first) = p.first() {
                e.push(first);
            }
            e
        } else {
            break;
        };
        out.extend_from_slice(&entry);
        if let Some(ref p) = prev
            && next_code < 4096
            && let Some(&first) = entry.first()
        {
            let mut new_entry = p.clone();
            new_entry.push(first);
            dict.push(new_entry);
            next_code += 1;
            if next_code == (1u16 << code_size) && code_size < 12 {
                code_size += 1;
            }
        }
        prev = Some(entry);
    }
    Ok(out)
}

/// Inspect JPEG dimensions and decode baseline SOF0 images in pure Rust;
/// progressive/exotic JPEGs fall back gracefully to metadata preview.
fn decode_jpeg_or_metadata(bytes: &[u8], file_bytes: u64) -> DecodedImage {
    let (w, h, progressive) = parse_jpeg_dimensions(bytes);
    if let Ok((dw, dh, rgba)) = decode_baseline_jpeg(bytes) {
        return DecodedImage {
            format_label: "JPEG".to_owned(),
            width: dw,
            height: dh,
            file_bytes,
            rgba: Some(Arc::from(rgba)),
            note: None,
        };
    }
    let kind = if progressive {
        "Progressive JPEG"
    } else {
        "JPEG"
    };
    DecodedImage {
        format_label: kind.to_owned(),
        width: w,
        height: h,
        file_bytes,
        rgba: None,
        note: Some(format!(
            "{kind} ({w}x{h}) — metadata preview (baseline SOF0 pixel decoding supported natively)"
        )),
    }
}

fn parse_jpeg_dimensions(bytes: &[u8]) -> (u32, u32, bool) {
    let mut i = 2usize;
    while i + 4 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if matches!(marker, 0xC0..=0xC2) && i + 7 < bytes.len() {
            let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            return (w, h, marker == 0xC2);
        }
        if len < 2 {
            break;
        }
        i += len;
    }
    (0, 0, false)
}

/// Compact pure-Rust baseline JPEG (SOF0, 8-bit, 1 or 3 components) decoder.
fn decode_baseline_jpeg(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        bail!("not a JPEG");
    }
    #[derive(Clone, Default)]
    struct HuffTable {
        symbols: Vec<u8>,
        max_code: [i32; 17],
        val_offset: [i32; 17],
    }
    impl HuffTable {
        fn build(counts: &[u8; 16], symbols: Vec<u8>) -> Self {
            let mut max_code = [-1i32; 17];
            let mut val_offset = [0i32; 17];
            let mut code = 0i32;
            let mut k = 0i32;
            for bits in 1..=16usize {
                let c = counts[bits - 1] as i32;
                if c > 0 {
                    val_offset[bits] = k - code;
                    code += c;
                    max_code[bits] = code - 1;
                    k += c;
                }
                code <<= 1;
            }
            Self {
                symbols,
                max_code,
                val_offset,
            }
        }
    }
    #[derive(Clone, Copy, Default)]
    struct Component {
        id: u8,
        h_samp: usize,
        v_samp: usize,
        qt_id: usize,
        dc_id: usize,
        ac_id: usize,
        dc_pred: i32,
    }

    let mut qtables = [[16i32; 64]; 4];
    let mut dc_tables: [Option<HuffTable>; 4] = Default::default();
    let mut ac_tables: [Option<HuffTable>; 4] = Default::default();
    let mut width = 0usize;
    let mut height = 0usize;
    let mut comps: Vec<Component> = Vec::new();
    let mut restart_interval = 0usize;
    let mut scan_start = None;

    let mut i = 2usize;
    while i + 2 <= bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xD9 {
            break;
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            bail!("truncated JPEG segment");
        }
        let seg = &bytes[i + 2..i + seg_len];
        match marker {
            0xDB => {
                // DQT
                let mut p = 0;
                while p < seg.len() {
                    let info = seg[p];
                    p += 1;
                    let prec = info >> 4;
                    let id = (info & 0x0F) as usize;
                    if id >= 4 || prec != 0 || p + 64 > seg.len() {
                        bail!("unsupported DQT");
                    }
                    for k in 0..64 {
                        qtables[id][k] = seg[p + k] as i32;
                    }
                    p += 64;
                }
            }
            0xC4 => {
                // DHT
                let mut p = 0;
                while p + 17 <= seg.len() {
                    let info = seg[p];
                    p += 1;
                    let tc = info >> 4;
                    let th = (info & 0x0F) as usize;
                    let mut counts = [0u8; 16];
                    counts.copy_from_slice(&seg[p..p + 16]);
                    p += 16;
                    let total: usize = counts.iter().map(|&c| c as usize).sum();
                    if th >= 4 || p + total > seg.len() {
                        bail!("invalid DHT");
                    }
                    let table = HuffTable::build(&counts, seg[p..p + total].to_vec());
                    p += total;
                    if tc == 0 {
                        dc_tables[th] = Some(table);
                    } else {
                        ac_tables[th] = Some(table);
                    }
                }
            }
            0xDD => {
                if seg.len() >= 2 {
                    restart_interval = u16::from_be_bytes([seg[0], seg[1]]) as usize;
                }
            }
            0xC0 => {
                // SOF0 baseline
                if seg.len() < 6 || seg[0] != 8 {
                    bail!("unsupported SOF0 precision");
                }
                height = u16::from_be_bytes([seg[1], seg[2]]) as usize;
                width = u16::from_be_bytes([seg[3], seg[4]]) as usize;
                validate_dims(width as u32, height as u32)?;
                let n = seg[5] as usize;
                if (n != 1 && n != 3) || seg.len() < 6 + n * 3 {
                    bail!("unsupported JPEG component count {n}");
                }
                comps.clear();
                for c in 0..n {
                    let id = seg[6 + c * 3];
                    let samp = seg[7 + c * 3];
                    let qt = seg[8 + c * 3] as usize;
                    comps.push(Component {
                        id,
                        h_samp: (samp >> 4).max(1) as usize,
                        v_samp: (samp & 0x0F).max(1) as usize,
                        qt_id: qt.min(3),
                        ..Default::default()
                    });
                }
            }
            0xC2 => bail!("progressive JPEG"),
            0xDA => {
                // SOS
                if seg.is_empty() {
                    bail!("invalid SOS");
                }
                let ns = seg[0] as usize;
                if ns != comps.len() || seg.len() < 1 + ns * 2 {
                    bail!("multi-scan JPEG not supported");
                }
                for c in 0..ns {
                    let cid = seg[1 + c * 2];
                    let td_ta = seg[2 + c * 2];
                    if let Some(comp) = comps.iter_mut().find(|cc| cc.id == cid) {
                        comp.dc_id = (td_ta >> 4).min(3) as usize;
                        comp.ac_id = (td_ta & 0x0F).min(3) as usize;
                    }
                }
                scan_start = Some(i + seg_len);
                break;
            }
            _ => {}
        }
        i += seg_len;
    }

    let Some(mut pos) = scan_start else {
        bail!("missing JPEG scan");
    };
    if width == 0 || height == 0 || comps.is_empty() {
        bail!("missing SOF0");
    }

    let max_h = comps.iter().map(|c| c.h_samp).max().unwrap_or(1);
    let max_v = comps.iter().map(|c| c.v_samp).max().unwrap_or(1);
    let mcu_w = max_h * 8;
    let mcu_h = max_v * 8;
    let mcus_x = width.div_ceil(mcu_w);
    let mcus_y = height.div_ceil(mcu_h);

    struct BitReader<'a> {
        data: &'a [u8],
        pos: usize,
        buf: u32,
        bits: u8,
    }
    impl<'a> BitReader<'a> {
        fn refill(&mut self) {
            while self.bits <= 24 && self.pos < self.data.len() {
                let b = self.data[self.pos];
                self.pos += 1;
                if b == 0xFF && self.pos < self.data.len() {
                    let next = self.data[self.pos];
                    if next == 0x00 {
                        self.pos += 1;
                    } else {
                        // Marker encountered; pad zeros
                        self.pos -= 1;
                        self.buf <<= 8;
                        self.bits += 8;
                        continue;
                    }
                }
                self.buf = (self.buf << 8) | (b as u32);
                self.bits += 8;
            }
        }
        fn read_bits(&mut self, n: u8) -> u32 {
            if n == 0 {
                return 0;
            }
            self.refill();
            if self.bits < n {
                return 0;
            }
            self.bits -= n;
            (self.buf >> self.bits) & ((1u32 << n) - 1)
        }
        fn decode_huff(&mut self, table: &HuffTable) -> Option<u8> {
            let mut code = 0i32;
            for len in 1..=16usize {
                code = (code << 1) | (self.read_bits(1) as i32);
                if code <= table.max_code[len] {
                    let idx = (code + table.val_offset[len]) as usize;
                    return table.symbols.get(idx).copied();
                }
            }
            None
        }
        fn align_restart(&mut self) {
            self.bits = 0;
            self.buf = 0;
            if self.pos + 1 < self.data.len()
                && self.data[self.pos] == 0xFF
                && (0xD0..=0xD7).contains(&self.data[self.pos + 1])
            {
                self.pos += 2;
            }
        }
    }

    const ZIGZAG: [usize; 64] = [
        0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27,
        20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
        58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
    ];
    let extend = |val: u32, bits: u8| -> i32 {
        if bits == 0 {
            return 0;
        }
        let half = 1u32 << (bits - 1);
        if val < half {
            (val as i32) - ((1i32 << bits) - 1)
        } else {
            val as i32
        }
    };

    let mut br = BitReader {
        data: bytes,
        pos,
        buf: 0,
        bits: 0,
    };
    let mut rgba = vec![255u8; width * height * 4];
    let mut mcu_index = 0usize;

    for my in 0..mcus_y {
        for mx in 0..mcus_x {
            if restart_interval > 0 && mcu_index > 0 && mcu_index.is_multiple_of(restart_interval) {
                br.align_restart();
                for c in &mut comps {
                    c.dc_pred = 0;
                }
            }
            mcu_index += 1;

            let mut comp_planes: Vec<Vec<f32>> = Vec::with_capacity(comps.len());
            for comp in &mut comps {
                let dc_tab = dc_tables[comp.dc_id].as_ref().context("missing DC table")?;
                let ac_tab = ac_tables[comp.ac_id].as_ref().context("missing AC table")?;
                let qt = &qtables[comp.qt_id];
                let pw = comp.h_samp * 8;
                let ph = comp.v_samp * 8;
                let mut plane = vec![0.0f32; pw * ph];

                for bv in 0..comp.v_samp {
                    for bh in 0..comp.h_samp {
                        let mut coeffs = [0i32; 64];
                        let s = br.decode_huff(dc_tab).context("DC decode")?;
                        let diff = extend(br.read_bits(s & 0x0F), s & 0x0F);
                        comp.dc_pred += diff;
                        coeffs[0] = comp.dc_pred * qt[0];
                        let mut k = 1usize;
                        while k < 64 {
                            let Some(rs) = br.decode_huff(ac_tab) else {
                                break;
                            };
                            if rs == 0 {
                                break;
                            }
                            let run = (rs >> 4) as usize;
                            let size = rs & 0x0F;
                            if size == 0 {
                                if run == 15 {
                                    k += 16;
                                } else {
                                    break;
                                }
                            } else {
                                k += run;
                                if k >= 64 {
                                    break;
                                }
                                let v = extend(br.read_bits(size), size);
                                coeffs[ZIGZAG[k]] = v * qt[k];
                                k += 1;
                            }
                        }
                        let block = idct_8x8(&coeffs);
                        for y in 0..8 {
                            for x in 0..8 {
                                plane[(bv * 8 + y) * pw + (bh * 8 + x)] = block[y * 8 + x];
                            }
                        }
                    }
                }
                comp_planes.push(plane);
            }

            for py in 0..mcu_h {
                let gy = my * mcu_h + py;
                if gy >= height {
                    continue;
                }
                for px in 0..mcu_w {
                    let gx = mx * mcu_w + px;
                    if gx >= width {
                        continue;
                    }
                    let sample = |ci: usize| -> f32 {
                        let c = &comps[ci];
                        let sx = (px * c.h_samp) / max_h;
                        let sy = (py * c.v_samp) / max_v;
                        comp_planes[ci][sy * (c.h_samp * 8) + sx]
                    };
                    let d = (gy * width + gx) * 4;
                    if comps.len() == 1 {
                        let y = (sample(0) + 128.0).clamp(0.0, 255.0) as u8;
                        rgba[d] = y;
                        rgba[d + 1] = y;
                        rgba[d + 2] = y;
                        rgba[d + 3] = 255;
                    } else {
                        let y = sample(0) + 128.0;
                        let cb = sample(1);
                        let cr = sample(2);
                        let r = (y + 1.402 * cr).clamp(0.0, 255.0) as u8;
                        let g = (y - 0.344136 * cb - 0.714136 * cr).clamp(0.0, 255.0) as u8;
                        let b = (y + 1.772 * cb).clamp(0.0, 255.0) as u8;
                        rgba[d] = r;
                        rgba[d + 1] = g;
                        rgba[d + 2] = b;
                        rgba[d + 3] = 255;
                    }
                }
            }
        }
    }
    let _ = &mut pos;
    Ok((width as u32, height as u32, rgba))
}

fn idct_8x8(coeffs: &[i32; 64]) -> [f32; 64] {
    use std::f32::consts::PI;
    let mut cos_tab = [[0.0f32; 8]; 8];
    for (u, row) in cos_tab.iter_mut().enumerate() {
        for (x, slot) in row.iter_mut().enumerate() {
            *slot = (((2 * x + 1) as f32) * (u as f32) * PI / 16.0).cos();
        }
    }
    let alpha = |u: usize| if u == 0 { 0.707_106_77f32 } else { 1.0f32 };
    let mut tmp = [0.0f32; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0f32;
            for u in 0..8 {
                sum += alpha(u) * (coeffs[y * 8 + u] as f32) * cos_tab[u][x];
            }
            tmp[y * 8 + x] = sum * 0.5;
        }
    }
    let mut out = [0.0f32; 64];
    for x in 0..8 {
        for y in 0..8 {
            let mut sum = 0.0f32;
            for v in 0..8 {
                sum += alpha(v) * tmp[v * 8 + x] * cos_tab[v][y];
            }
            out[y * 8 + x] = sum * 0.5;
        }
    }
    out
}

fn inspect_webp_metadata(bytes: &[u8], file_bytes: u64) -> DecodedImage {
    let mut w = 0u32;
    let mut h = 0u32;
    let mut kind = "WebP";
    if bytes.len() >= 30 {
        match &bytes[12..16] {
            b"VP8 " => {
                kind = "WebP (Lossy VP8)";
                if bytes[23] == 0x9D && bytes[24] == 0x01 && bytes[25] == 0x2A {
                    w = (u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF) as u32;
                    h = (u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF) as u32;
                }
            }
            b"VP8L" if bytes.len() >= 25 => {
                kind = "WebP (Lossless VP8L)";
                let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
                w = (bits & 0x3FFF) + 1;
                h = ((bits >> 14) & 0x3FFF) + 1;
            }
            b"VP8X" if bytes.len() >= 30 => {
                kind = "WebP (Extended VP8X)";
                w = (u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]) & 0x00FF_FFFF) + 1;
                h = (u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]) & 0x00FF_FFFF) + 1;
            }
            _ => {}
        }
    }
    DecodedImage {
        format_label: kind.to_owned(),
        width: w,
        height: h,
        file_bytes,
        rgba: None,
        note: Some(format!("{kind} ({w}x{h}) — metadata preview")),
    }
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let prefix = std::str::from_utf8(&bytes[..bytes.len().min(512)]).unwrap_or("");
    prefix.contains("<svg")
}

/// Lightweight SVG preview rasterizer supporting `viewBox`/`width`/`height` and
/// basic primitives (`<rect>`, `<circle>`, `<ellipse>`, `<line>`); users can
/// toggle to the full XML source editor anytime.
fn decode_svg_basic(bytes: &[u8], file_bytes: u64) -> DecodedImage {
    let text = String::from_utf8_lossy(bytes);
    let (vb_x, vb_y, vb_w, vb_h) = parse_svg_viewbox(&text);
    let out_w = (vb_w.round() as u32).clamp(64, 512);
    let out_h = (vb_h.round() as u32).clamp(64, 512);
    let sx = out_w as f32 / vb_w.max(1.0);
    let sy = out_h as f32 / vb_h.max(1.0);

    let mut rgba = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
    let mut drew_any = false;

    let mut cursor = text.as_ref();
    while let Some(lt) = cursor.find('<') {
        cursor = &cursor[lt + 1..];
        let Some(gt) = cursor.find('>') else { break };
        let tag = &cursor[..gt];
        cursor = &cursor[gt + 1..];
        let trimmed = tag.trim();
        if let Some(rest) = trimmed.strip_prefix("rect") {
            let x = svg_attr_f32(rest, "x").unwrap_or(0.0) - vb_x;
            let y = svg_attr_f32(rest, "y").unwrap_or(0.0) - vb_y;
            let rw = svg_attr_f32(rest, "width").unwrap_or(vb_w);
            let rh = svg_attr_f32(rest, "height").unwrap_or(vb_h);
            let color = svg_attr_color(rest, "fill").unwrap_or([210, 220, 224, 255]);
            if color[3] > 0 {
                let x0 = ((x * sx).floor() as i32).max(0) as u32;
                let y0 = ((y * sy).floor() as i32).max(0) as u32;
                let x1 = (((x + rw) * sx).ceil() as u32).min(out_w);
                let y1 = (((y + rh) * sy).ceil() as u32).min(out_h);
                for py in y0..y1 {
                    for px in x0..x1 {
                        blend_px(&mut rgba, out_w, px, py, color);
                    }
                }
                drew_any = true;
            }
        } else if let Some(rest) = trimmed.strip_prefix("circle") {
            let cx = (svg_attr_f32(rest, "cx").unwrap_or(vb_w / 2.0) - vb_x) * sx;
            let cy = (svg_attr_f32(rest, "cy").unwrap_or(vb_h / 2.0) - vb_y) * sy;
            let r = svg_attr_f32(rest, "r").unwrap_or(0.0) * sx.min(sy);
            let color = svg_attr_color(rest, "fill").unwrap_or([210, 220, 224, 255]);
            if r > 0.0 && color[3] > 0 {
                let r2 = r * r;
                let x0 = ((cx - r).floor() as i32).max(0) as u32;
                let y0 = ((cy - r).floor() as i32).max(0) as u32;
                let x1 = ((cx + r).ceil() as u32).min(out_w);
                let y1 = ((cy + r).ceil() as u32).min(out_h);
                for py in y0..y1 {
                    for px in x0..x1 {
                        let dx = px as f32 + 0.5 - cx;
                        let dy = py as f32 + 0.5 - cy;
                        if dx * dx + dy * dy <= r2 {
                            blend_px(&mut rgba, out_w, px, py, color);
                        }
                    }
                }
                drew_any = true;
            }
        } else if let Some(rest) = trimmed.strip_prefix("ellipse") {
            let cx = (svg_attr_f32(rest, "cx").unwrap_or(vb_w / 2.0) - vb_x) * sx;
            let cy = (svg_attr_f32(rest, "cy").unwrap_or(vb_h / 2.0) - vb_y) * sy;
            let rx = (svg_attr_f32(rest, "rx").unwrap_or(0.0) * sx).max(0.1);
            let ry = (svg_attr_f32(rest, "ry").unwrap_or(0.0) * sy).max(0.1);
            let color = svg_attr_color(rest, "fill").unwrap_or([210, 220, 224, 255]);
            if color[3] > 0 {
                for py in 0..out_h {
                    for px in 0..out_w {
                        let dx = (px as f32 + 0.5 - cx) / rx;
                        let dy = (py as f32 + 0.5 - cy) / ry;
                        if dx * dx + dy * dy <= 1.0 {
                            blend_px(&mut rgba, out_w, px, py, color);
                        }
                    }
                }
                drew_any = true;
            }
        }
    }

    DecodedImage {
        format_label: "SVG".to_owned(),
        width: out_w,
        height: out_h,
        file_bytes,
        rgba: drew_any.then(|| Arc::from(rgba)),
        note: if drew_any {
            None
        } else {
            Some("Complex vector SVG — click Source to inspect or edit XML".to_owned())
        },
    }
}

fn blend_px(rgba: &mut [u8], w: u32, x: u32, y: u32, src: [u8; 4]) {
    let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
    if idx + 3 >= rgba.len() {
        return;
    }
    let a = src[3] as f32 / 255.0;
    let inv = 1.0 - a;
    rgba[idx] = (src[0] as f32 * a + rgba[idx] as f32 * inv).round() as u8;
    rgba[idx + 1] = (src[1] as f32 * a + rgba[idx + 1] as f32 * inv).round() as u8;
    rgba[idx + 2] = (src[2] as f32 * a + rgba[idx + 2] as f32 * inv).round() as u8;
    rgba[idx + 3] = ((a + (rgba[idx + 3] as f32 / 255.0) * inv).min(1.0) * 255.0).round() as u8;
}

fn parse_svg_viewbox(text: &str) -> (f32, f32, f32, f32) {
    if let Some(vb) = svg_attr_str(text, "viewBox") {
        let nums: Vec<f32> = vb
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter_map(|p| p.parse::<f32>().ok())
            .collect();
        if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
            return (nums[0], nums[1], nums[2], nums[3]);
        }
    }
    let w = svg_attr_f32(text, "width").unwrap_or(256.0);
    let h = svg_attr_f32(text, "height").unwrap_or(256.0);
    (0.0, 0.0, w.max(1.0), h.max(1.0))
}

fn svg_attr_str<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=");
    let pos = tag.find(&needle)?;
    let rest = tag[pos + needle.len()..].trim_start();
    let quote = rest.bytes().next()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let inner = &rest[1..];
    let end = inner.find(quote as char)?;
    Some(&inner[..end])
}

fn svg_attr_f32(tag: &str, name: &str) -> Option<f32> {
    let raw = svg_attr_str(tag, name)?;
    let trimmed = raw
        .trim()
        .trim_end_matches("px")
        .trim_end_matches("pt")
        .trim();
    trimmed.parse::<f32>().ok()
}

fn svg_attr_color(tag: &str, name: &str) -> Option<[u8; 4]> {
    let raw = svg_attr_str(tag, name)?.trim().to_ascii_lowercase();
    if raw == "none" || raw == "transparent" {
        return Some([0, 0, 0, 0]);
    }
    if let Some(hex) = raw.strip_prefix('#') {
        if hex.len() == 3 {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            return Some([r, g, b, 255]);
        }
        if hex.len() == 6 {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            return Some([r, g, b, 255]);
        }
    }
    match raw.as_str() {
        "black" => Some([0, 0, 0, 255]),
        "white" => Some([255, 255, 255, 255]),
        "red" => Some([220, 60, 60, 255]),
        "green" => Some([60, 180, 90, 255]),
        "blue" => Some([70, 130, 230, 255]),
        "yellow" => Some([235, 200, 70, 255]),
        "orange" => Some([235, 145, 55, 255]),
        "purple" => Some([165, 95, 210, 255]),
        "gray" | "grey" => Some([140, 145, 150, 255]),
        _ => None,
    }
}
