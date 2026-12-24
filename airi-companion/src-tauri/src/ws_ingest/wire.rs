//! AIR2 = magic, 4-byte big-endian JSON length, metadata, one JPEG.
//! Only authenticated v2 connections reach this parser.
use super::IngestPacket;

pub(super) fn decode(bytes: &[u8]) -> Option<(IngestPacket, &[u8])> {
    let body = bytes.strip_prefix(b"AIR2")?;
    let size = u32::from_be_bytes(body.get(..4)?.try_into().ok()?) as usize;
    if !(2..=4096).contains(&size) {
        return None;
    }
    let jpeg = body.get(4 + size..)?;
    if !(4..=2_100_000).contains(&jpeg.len())
        || !jpeg.starts_with(&[0xff, 0xd8])
        || !jpeg.ends_with(&[0xff, 0xd9])
    {
        return None;
    }
    let packet = serde_json::from_slice(&body[4..4 + size]).ok()?;
    match &packet {
        IngestPacket::VideoFrame {
            jpeg_base64,
            width,
            height,
            video_id,
            ..
        } if jpeg_base64.is_empty()
            && !video_id.is_empty()
            && (1..=4096).contains(width)
            && (1..=4096).contains(height) =>
        {
            Some((packet, jpeg))
        }
        _ => None,
    }
}

pub(super) fn key(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binary_metadata_is_bounded_and_only_frames_are_allowed() {
        assert!(decode(b"AIR2\xff\xff\xff\xff").is_none());
        assert!(decode(b"AIR2\0\0\0\x20abc").is_none());
        assert!(decode(b"AIR2\0\0\0\x0f{\"type\":\"ping\"}\xff\xd8\xff\xd9").is_none());
        assert!(!key("https://private/video?q=1"));
        assert!(key("web-abcd_321"));
    }
}
