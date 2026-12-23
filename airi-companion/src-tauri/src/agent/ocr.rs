//! Only run on an already admitted frame, never initiate a capture or network request.
use super::StoredKeyframe;

pub(super) async fn read(frame: &StoredKeyframe) -> Option<String> {
    let jpeg = frame.data_url.clone()?;
    tokio::time::timeout(
        std::time::Duration::from_millis(1400),
        tokio::task::spawn_blocking(move || recognize(&jpeg)),
    )
    .await
    .ok()?
    .ok()?
}

#[cfg(windows)]
fn recognize(url: &str) -> Option<String> {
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
        for word in line.Words().ok()? {
            height = height.max(word.BoundingRect().ok()?.Height as u32);
        }
        if height >= 12 && !crate::memory_store::is_sensitive_memory_text("", &text) {
            rows.push((height, text))
        }
    }
    rows.sort_by_key(|(h, _)| std::cmp::Reverse(*h));
    let msg = rows
        .into_iter()
        .take(5)
        .map(|(_, line)| line)
        .collect::<Vec<_>>()
        .join(" / ");
    (!msg.is_empty()).then(|| msg.chars().take(240).collect())
}
#[cfg(not(windows))]
fn recognize(_: &str) -> Option<String> {
    None
}
