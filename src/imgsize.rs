//! Kích thước ảnh đọc từ header (PNG/JPEG/GIF/WebP), không decode. Web cần nó để giữ chỗ cho
//! `<img loading=lazy>`: ảnh chưa tải cao 0px, cuộn lên tới đâu nó phình ra tới đó và đẩy chữ đang đọc.

use std::io::Read;
use std::path::Path;

/// JPEG có thể nhét EXIF/ICC trước SOF; 256 KiB là đủ cho ảnh chụp màn hình lẫn ảnh điện thoại.
const HEAD: u64 = 256 * 1024;

pub fn dims(path: &Path) -> Option<(u32, u32)> {
    let mut b = Vec::new();
    std::fs::File::open(path).ok()?.take(HEAD).read_to_end(&mut b).ok()?;
    parse(&b).filter(|&(w, h)| w > 0 && h > 0)
}

fn be16(b: &[u8], i: usize) -> Option<u32> { Some(u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?]) as u32) }
fn le16(b: &[u8], i: usize) -> Option<u32> { Some(u16::from_le_bytes([*b.get(i)?, *b.get(i + 1)?]) as u32) }
fn le24(b: &[u8], i: usize) -> Option<u32> { Some(le16(b, i)? | (*b.get(i + 2)? as u32) << 16) }

pub fn parse(b: &[u8]) -> Option<(u32, u32)> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        let be32 = |i: usize| -> Option<u32> { Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?)) };
        return Some((be32(16)?, be32(20)?));
    }
    if b.starts_with(b"GIF8") { return Some((le16(b, 6)?, le16(b, 8)?)); }
    if b.len() > 30 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        return match &b[12..16] {
            b"VP8 " => Some((le16(b, 26)? & 0x3fff, le16(b, 28)? & 0x3fff)),
            b"VP8L" => { let (b0, b1, b2, b3) = (b[21] as u32, b[22] as u32, b[23] as u32, b[24] as u32);
                Some((1 + (((b1 & 0x3f) << 8) | b0), 1 + (((b3 & 0xf) << 10) | (b2 << 2) | ((b1 & 0xc0) >> 6)))) }
            b"VP8X" => Some((1 + le24(b, 24)?, 1 + le24(b, 27)?)),
            _ => None,
        };
    }
    if b.starts_with(&[0xff, 0xd8]) {
        let mut i = 2;
        while i + 3 < b.len() {
            if b[i] != 0xff { i += 1; continue; }
            let m = b[i + 1];
            if m == 0xff { i += 1; continue; }
            if m == 0xd8 || m == 0x01 || (0xd0..=0xd7).contains(&m) { i += 2; continue; }
            // SOF0..SOF15 trừ DHT (C4), JPG (C8), DAC (CC): [len 2][precision 1][h 2][w 2].
            if (0xc0..=0xcf).contains(&m) && m != 0xc4 && m != 0xc8 && m != 0xcc { return Some((be16(b, i + 7)?, be16(b, i + 5)?)); }
            i += 2 + be16(b, i + 2)? as usize;
        }
    }
    None
}

/// PNG có kênh trong suốt (RGBA/LA, hoặc bảng màu kèm tRNS): đổi sang JPEG là nền thành đen ⇒ không làm bản nhẹ.
pub fn png_alpha(b: &[u8]) -> bool {
    if !b.starts_with(b"\x89PNG\r\n\x1a\n") || b.len() < 26 { return false; }
    if matches!(b[25], 4 | 6) { return true; }
    let mut i = 8;
    while i + 8 <= b.len() {
        let n = u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
        match &b[i + 4..i + 8] { b"tRNS" => return true, b"IDAT" => return false, _ => {} }
        i += 12 + n;
    }
    false
}

/// RGBA/LA mà mọi pixel đều đục (ảnh chụp màn hình hay lưu kiểu này) thì JPEG vẫn an toàn. Phải decode cả ảnh
/// nên chỉ gọi khi header đã báo có alpha; lỗi decode ⇒ coi như trong suốt (không làm bản nhẹ).
pub fn png_opaque(path: &Path) -> bool {
    let Ok(f) = std::fs::File::open(path) else { return false };
    let mut d = png::Decoder::new(std::io::BufReader::new(f)); d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let Ok(mut r) = d.read_info() else { return false };
    let Some(n) = r.output_buffer_size() else { return false }; let mut buf = vec![0u8; n];
    let Ok(info) = r.next_frame(&mut buf) else { return false };
    let step = match info.color_type { png::ColorType::Rgba => 4, png::ColorType::GrayscaleAlpha => 2, _ => return true };
    buf[..info.buffer_size()].chunks_exact(step).all(|p| p[step - 1] == 255)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn png_gif_jpeg_webp() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec(); png.extend([0, 0, 3, 12, 0, 0, 6, 152]);
        assert_eq!(parse(&png), Some((780, 1688)));
        assert_eq!(parse(b"GIF89a\x10\x00\x20\x00"), Some((16, 32)));
        // APP0 dài 16 rồi SOF0 (h=100, w=200): phải nhảy qua APP0 theo độ dài chứ không dò byte.
        let mut j = vec![0xff, 0xd8, 0xff, 0xe0, 0, 16]; j.extend([0u8; 14]); j.extend([0xff, 0xc0, 0, 17, 8, 0, 100, 0, 200, 3]);
        assert_eq!(parse(&j), Some((200, 100)));
        let mut w = b"RIFF\0\0\0\0WEBPVP8X".to_vec(); w.extend([0u8; 8]); w.extend([0x0f, 0x03, 0, 0x97, 0x06, 0]); w.extend([0u8; 4]);
        assert_eq!(parse(&w), Some((784, 1688)));
        assert_eq!(parse(b"not an image at all"), None);
        let mut rgba = png.clone(); rgba.extend([8, 6, 0, 0, 0]); assert!(png_alpha(&rgba));
        for (px, want) in [([9u8, 9, 9, 255], true), ([9, 9, 9, 0], false)] {
            let f = std::env::temp_dir().join(format!("devhub-opaque-{want}.png"));
            { let mut e = png::Encoder::new(std::fs::File::create(&f).unwrap(), 2, 1); e.set_color(png::ColorType::Rgba); e.set_depth(png::BitDepth::Eight);
              let mut data = vec![1, 2, 3, 255]; data.extend(px); e.write_header().unwrap().write_image_data(&data).unwrap(); }
            assert_eq!(png_opaque(&f), want); let _ = std::fs::remove_file(&f);
        }
        let mut rgb = png.clone(); rgb.extend([8, 2, 0, 0, 0]); rgb.extend([0, 0, 0, 0]); rgb.extend(b"IDAT"); assert!(!png_alpha(&rgb));
    }
}
