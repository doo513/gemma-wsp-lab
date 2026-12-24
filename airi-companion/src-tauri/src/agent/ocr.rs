//! Only run on an already admitted frame, never initiate a capture or network request.
use super::StoredKeyframe;
use serde_json::{json, Value};

pub(super) async fn read(frame: &StoredKeyframe) -> Option<String> {
    let words = lines(frame).await;
    if words.is_empty() {
        return None;
    }
    Some(
        words
            .iter()
            .filter_map(|v| v["text"].as_str())
            .collect::<Vec<_>>()
            .join(" / "),
    )
}

pub(super) async fn lines(frame: &StoredKeyframe) -> Vec<Value> {
    let Some(jpeg) = frame.data_url.clone() else {
        return Vec::new();
    };
    tokio::time::timeout(
        std::time::Duration::from_millis(1400),
        tokio::task::spawn_blocking(move || recognize(&jpeg)),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .flatten()
    .unwrap_or_default()
}

#[cfg(windows)]
fn recognize(url: &str) -> Option<Vec<Value>> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use windows::{
        core::HSTRING, Globalization::Language, Graphics::Imaging::BitmapDecoder,
        Media::Ocr::OcrEngine, Security::Cryptography::CryptographicBuffer,
        Storage::Streams::InMemoryRandomAccessStream,
    };
    let bytes = STANDARD.decode(url.split_once("base64,")?.1).ok()?;
    let buffer = CryptographicBuffer::CreateFromByteArray(&bytes).ok()?;
    let stream = InMemoryRandomAccessStream::new().ok()?;
    stream.WriteAsync(&buffer).ok()?.join().ok()?;
    stream.Seek(0).ok()?;
    let decoder = BitmapDecoder::CreateAsync(&stream).ok()?.join().ok()?;
    if decoder.PixelWidth().ok()? > 2560 || decoder.PixelHeight().ok()? > 2560 {
        return None;
    }
    let bitmap = decoder.GetSoftwareBitmapAsync().ok()?.join().ok()?;
    let ko = Language::CreateLanguage(&HSTRING::from("ko")).ok()?;
    let engine = OcrEngine::TryCreateFromLanguage(&ko)
        .or_else(|_| OcrEngine::TryCreateFromUserProfileLanguages())
        .ok()?;
    let recognized = engine.RecognizeAsync(&bitmap).ok()?.join().ok()?;
    let mut rows = Vec::new();
    for line in recognized.Lines().ok()? {
        let text = line.Text().ok()?.to_string_lossy();
        if text.trim().chars().count() < 3 {
            continue;
        }
        let mut height = 0;
        let (mut x, mut y, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
        for word in line.Words().ok()? {
            let b = word.BoundingRect().ok()?;
            height = height.max(b.Height as u32);
            x = x.min(b.X as u32);
            y = y.min(b.Y as u32);
            right = right.max((b.X + b.Width) as u32);
            bottom = bottom.max((b.Y + b.Height) as u32);
        }
        if height >= 12 && !crate::memory_store::is_sensitive_memory_text("", &text) {
            rows.push((height,json!({"text":text.chars().take(96).collect::<String>(),"boxPx":[x,y,right,bottom]})))
        }
    }
    rows.sort_by_key(|(h, _)| std::cmp::Reverse(*h as u32));
    Some(rows.into_iter().take(6).map(|(_, row)| row).collect())
}
#[cfg(not(windows))]
fn recognize(_: &str) -> Option<Vec<Value>> {
    None
}

pub(super) async fn crop(frame: &StoredKeyframe, region: &str) -> Option<String> {
    let url = frame.data_url.clone()?;
    let region = region.to_owned();
    tokio::task::spawn_blocking(move || crop_url(&url, &region))
        .await
        .ok()?
}

#[cfg(not(windows))]
fn crop_url(_: &str, _: &str) -> Option<String> {
    None
}

#[cfg(windows)]
fn crop_url(url: &str, region: &str) -> Option<String> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use windows::{
        Graphics::Imaging::{
            BitmapAlphaMode, BitmapBounds, BitmapDecoder, BitmapPixelFormat, BitmapTransform,
            ColorManagementMode, ExifOrientationMode,
        },
        Security::Cryptography::CryptographicBuffer,
        Storage::Streams::InMemoryRandomAccessStream,
    };
    let bytes = STANDARD.decode(url.split_once("base64,")?.1).ok()?;
    let buf = CryptographicBuffer::CreateFromByteArray(&bytes).ok()?;
    let stream = InMemoryRandomAccessStream::new().ok()?;
    stream.WriteAsync(&buf).ok()?.join().ok()?;
    stream.Seek(0).ok()?;
    let d = BitmapDecoder::CreateAsync(&stream).ok()?.join().ok()?;
    let (w, h) = (d.PixelWidth().ok()?, d.PixelHeight().ok()?);
    if w > 2560 || h > 2560 || w < 4 || h < 4 {
        return None;
    }
    let (x, y, width, height) = match region {
        "top" => (0, 0, w, h / 2),
        "bottom" => (0, h / 2, w, h - h / 2),
        "left" => (0, 0, w / 2, h),
        "right" => (w / 2, 0, w - w / 2, h),
        "center" => (w / 4, h / 4, w / 2, h / 2),
        _ => return None,
    };
    let transform = BitmapTransform::new().ok()?;
    transform
        .SetBounds(BitmapBounds {
            X: x,
            Y: y,
            Width: width,
            Height: height,
        })
        .ok()?;
    let pixels = d
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Ignore,
            &transform,
            ExifOrientationMode::IgnoreExifOrientation,
            ColorManagementMode::DoNotColorManage,
        )
        .ok()?
        .join()
        .ok()?
        .DetachPixelData()
        .ok()?;
    if pixels.len() != width as usize * height as usize * 4 {
        return None;
    }
    crate::visual_sensing::encode_bgra_1280_jpeg_public(&pixels, width, height)
}
