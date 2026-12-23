'use strict'

/**
 * AIRI Companion Bridge — Content Script (YouTube Adapter v1)
 *
 * Streams:
 * 1. `media_state` on play/pause/seek/ratechange/navigation + 3s heartbeat
 * 2. `video_frame` (live only up to 1 FPS; one requested still on VOD, never on ads)
 *    with automatic `tabCapture` crop-rect metadata fallback if canvas is tainted by CORS/DRM.
 * 3. `caption_or_chat` from YouTube DOM captions (`.ytp-caption-segment`) and live chat iframe.
 */

;(() => {
  if (window.__AIRI_BRIDGE_CONTENT_LOADED__) return
  window.__AIRI_BRIDGE_CONTENT_LOADED__ = true

  const MAX_EDGE = 1024
  const JPEG_QUALITY = 0.78
  const DIFF_W = 16
  const DIFF_H = 9
  const FRAME_INTERVAL_MS = 1000
  const HEARTBEAT_MS = 3000
  const CAPTION_DEBOUNCE_MS = 350

  let active = false
  let videoEl = null
  let frameTimer = null
  let heartbeatTimer = null
  let captionObserver = null
  let captionDebounceTimer = null
  let lastCaptionRaw = ''
  let lastCaptionSent = ''
  let lastChatSentMs = 0
  let seenChatIds = new Set()
  let lastHref = location.href
  let lastVodIndexedId = ''
  let canvasTainted = false
  let prevDiffLuma = null
  let lastFrameSentMs = 0

  const captureCanvas = document.createElement('canvas')
  const captureCtx = captureCanvas.getContext('2d', { willReadFrequently: false })
  const diffCanvas = document.createElement('canvas')
  diffCanvas.width = DIFF_W
  diffCanvas.height = DIFF_H
  const diffCtx = diffCanvas.getContext('2d', { willReadFrequently: true })

  function safeSend(msg) {
    try {
      chrome.runtime.sendMessage(msg).catch(() => {})
    } catch {}
  }

  function isWatchableUrl(href = location.href) {
    try {
      const u = new URL(href)
      const p = u.pathname.toLowerCase()
      return p === '/watch' || p.startsWith('/live/') || p.startsWith('/shorts/')
    } catch {
      return false
    }
  }

  function detectYouTubeAd() {
    const player = document.querySelector('.html5-video-player')
    if (player && (player.classList.contains('ad-showing') || player.classList.contains('ad-interrupting'))) {
      return true
    }
    return [...document.querySelectorAll('.ytp-ad-player-overlay, .ytp-ad-player-overlay-layout, .ytp-ad-simple-ad-badge')]
      .some(el => el.getClientRects().length && getComputedStyle(el).visibility !== 'hidden')
  }

  function detectYouTubeLive(video) {
    // /live/ links may become replays. NaN duration also occurs during ordinary VOD startup.
    if (!video || video.readyState < 1) return false
    const badge = document.querySelector('.ytp-live-badge')
    return Boolean(badge && badge.getClientRects().length && getComputedStyle(badge).visibility !== 'hidden') ||
      video.duration === Infinity
  }

  function readTitle() {
    const h1 =
      document.querySelector('h1.ytd-watch-metadata yt-formatted-string') ||
      document.querySelector('ytd-reel-video-renderer[is-active] h2') ||
      document.querySelector('h1.title')
    const raw = (h1?.textContent || document.title || '').replace(/\s+/g, ' ').trim()
    return raw.replace(/^\(\d+\)\s*/, '').replace(/\s*[-–—]\s*YouTube\s*$/i, '').trim()
  }

  function readChannel() {
    const ch =
      document.querySelector('#owner #channel-name a') ||
      document.querySelector('ytd-channel-name a') ||
      document.querySelector('ytd-reel-video-renderer[is-active] ytd-channel-name a')
    return (ch?.textContent || '').replace(/\s+/g, ' ').trim()
  }

  function findPrimaryVideo() {
    const shortsActive = document.querySelector('ytd-reel-video-renderer[is-active] video')
    if (shortsActive && shortsActive.readyState >= 1) return shortsActive
    const main = document.querySelector('video.html5-main-video')
    if (main) return main
    const list = Array.from(document.querySelectorAll('video'))
    return list.find(v => v.videoWidth > 0 && v.videoHeight > 0) || list[0] || null
  }

  function buildMediaStatePacket() {
    const v = videoEl || findPrimaryVideo()
    const watchable = isWatchableUrl()
    const isAd = watchable && detectYouTubeAd()
    const isLive = watchable && detectYouTubeLive(v)
    const positionMs = v && Number.isFinite(v.currentTime) ? Math.max(0, Math.round(v.currentTime * 1000)) : 0
    const durationMs = v && Number.isFinite(v.duration) && v.duration > 0 ? Math.round(v.duration * 1000) : 0
    return {
      type: 'media_state',
      site: 'youtube',
      url: location.href,
      title: readTitle(),
      channel: readChannel(),
      isLive,
      isAd,
      paused: !v || v.paused || v.ended || !watchable,
      positionMs,
      durationMs,
      playbackRate: v?.playbackRate || 1.0,
    }
  }

  function pushMediaState(event) {
    if (!active) return
    safeSend({ target: 'background', packet: { ...buildMediaStatePacket(), seeked: event?.type === 'seeked' } })
  }

  function attachVideoListeners(nextVideo) {
    if (videoEl === nextVideo) return
    if (videoEl) {
      for (const ev of ['play', 'pause', 'seeked', 'ratechange', 'loadedmetadata']) {
        videoEl.removeEventListener(ev, pushMediaState)
      }
    }
    videoEl = nextVideo
    canvasTainted = false
    prevDiffLuma = null
    if (videoEl) {
      for (const ev of ['play', 'pause', 'seeked', 'ratechange', 'loadedmetadata']) {
        videoEl.addEventListener(ev, pushMediaState, { passive: true })
      }
    }
  }

  function computeLumaDiff(video) {
    if (!diffCtx) return { meanDiff: 25, sceneCut: false }
    diffCtx.drawImage(video, 0, 0, DIFF_W, DIFF_H)
    const data = diffCtx.getImageData(0, 0, DIFF_W, DIFF_H).data
    const luma = new Uint8Array(DIFF_W * DIFF_H)
    for (let i = 0, p = 0; i < luma.length; i += 1, p += 4) {
      luma[i] = (data[p] * 77 + data[p + 1] * 150 + data[p + 2] * 29) >> 8
    }
    if (!prevDiffLuma) {
      prevDiffLuma = luma
      return { meanDiff: 30, sceneCut: true }
    }
    let sum = 0
    for (let i = 0; i < luma.length; i += 1) {
      sum += Math.abs(luma[i] - prevDiffLuma[i])
    }
    const meanDiff = sum / luma.length
    prevDiffLuma = luma
    return { meanDiff, sceneCut: meanDiff >= 18 }
  }

  function captureVideoFrameTick(request = null) {
    if (!active) return
    if (location.href !== lastHref) {
      lastHref = location.href
      lastCaptionRaw = ''
      lastCaptionSent = ''
      seenChatIds.clear()
      prevDiffLuma = null
      canvasTainted = false
      attachVideoListeners(findPrimaryVideo())
      pushMediaState()
    }
    const v = findPrimaryVideo()
    attachVideoListeners(v)
    const videoId = extractVideoId(location.href)
    const requestId = request?.requestId || ''
    if (requestId && (!videoId || request.videoId !== videoId)) return
    if (!requestId && !detectYouTubeLive(v)) return
    if (!v || !isWatchableUrl() || detectYouTubeAd() || (!requestId && v.paused) || v.ended || v.readyState < 2) {
      return
    }
    const vw = v.videoWidth
    const vh = v.videoHeight
    if (!vw || !vh) return

    const nowMs = Date.now()
    const mediaPosMs = Math.max(0, Math.round((v.currentTime || 0) * 1000))

    if (canvasTainted) {
      const r = v.getBoundingClientRect()
      if (r.width > 32 && r.height > 32) {
        safeSend({
          target: 'background',
          tabCropFallback: {
            videoId, requestId,
            rect: {
              x: r.left / Math.max(1, window.innerWidth),
              y: r.top / Math.max(1, window.innerHeight),
              w: r.width / Math.max(1, window.innerWidth),
              h: r.height / Math.max(1, window.innerHeight),
            },
            mediaPosMs,
            wallMs: nowMs,
          },
        })
      }
      return
    }

    try {
      const { meanDiff, sceneCut } = computeLumaDiff(v)
      // Skip unchanged static frames except every 4s heartbeat
      if (!requestId && !sceneCut && meanDiff < 2.2 && nowMs - lastFrameSentMs < 4000) {
        return
      }
      const scale = Math.min(1, MAX_EDGE / Math.max(vw, vh))
      const tw = Math.max(64, Math.round(vw * scale))
      const th = Math.max(64, Math.round(vh * scale))
      if (captureCanvas.width !== tw || captureCanvas.height !== th) {
        captureCanvas.width = tw
        captureCanvas.height = th
      }
      captureCtx.drawImage(v, 0, 0, tw, th)
      const dataUrl = captureCanvas.toDataURL('image/jpeg', JPEG_QUALITY)
      const jpegBase64 = dataUrl.split('base64,')[1] || ''
      if (!jpegBase64) return
      lastFrameSentMs = nowMs
      safeSend({
        target: 'background',
        packet: {
          type: 'video_frame', videoId, requestId,
          jpegBase64,
          width: tw,
          height: th,
          mediaPosMs,
          wallMs: nowMs,
          sceneCut,
        },
      })
    } catch {
      // CORS/DRM tainted video -> delegate cleanly to offscreen tabCapture rect crop
      canvasTainted = true
      if (requestId) captureVideoFrameTick(request)
    }
  }

  function extractDeltaCaption(prev, next) {
    if (!prev) return next
    if (next === prev || prev.endsWith(next)) return ''
    if (next.startsWith(prev)) {
      return next.slice(prev.length).trim()
    }
    // Check rolling suffix-prefix overlap (YouTube 2-line captions)
    const maxOverlap = Math.min(prev.length, next.length)
    for (let k = maxOverlap; k >= 4; k -= 1) {
      if (prev.endsWith(next.slice(0, k))) {
        return next.slice(k).trim()
      }
    }
    return next
  }

  function readCaptionText() {
    const segs = Array.from(document.querySelectorAll('.ytp-caption-window-container .ytp-caption-segment'))
    if (!segs.length) return ''
    return segs
      .map(el => (el.textContent || '').replace(/\s+/g, ' ').trim())
      .filter(Boolean)
      .join(' ')
      .trim()
  }

  function pollCaptionsAndChat() {
    if (!active || !isWatchableUrl() || detectYouTubeAd()) return
    const currentText = readCaptionText()
    if (currentText && currentText !== lastCaptionRaw) {
      lastCaptionRaw = currentText
      clearTimeout(captionDebounceTimer)
      captionDebounceTimer = setTimeout(() => {
        if (!active || !isWatchableUrl() || detectYouTubeAd()) return
        const stabilized = readCaptionText()
        if (!stabilized) return
        const delta = extractDeltaCaption(lastCaptionSent, stabilized)
        if (delta && delta.length >= 2) {
          lastCaptionSent = stabilized
          const v = videoEl || findPrimaryVideo()
          const mediaPosMs = v && Number.isFinite(v.currentTime) ? Math.max(0, Math.round(v.currentTime * 1000)) : 0
          safeSend({
            target: 'background',
            packet: {
              type: 'caption_or_chat',
              kind: 'caption',
              text: delta,
              mediaPosMs,
              wallMs: Date.now(),
            },
          })
        }
      }, CAPTION_DEBOUNCE_MS)
    }

    // Optional live chat sampler (rate-limited to <=1 msg / 1.5s)
    const now = Date.now()
    if (now - lastChatSentMs >= 1500) {
      try {
        const iframe = document.querySelector('iframe#chatframe')
        const chatDoc = iframe?.contentDocument
        if (chatDoc) {
          const items = chatDoc.querySelectorAll('yt-live-chat-text-message-renderer')
          const last = items[items.length - 1]
          const msgId = last?.id || ''
          if (last && msgId && !seenChatIds.has(msgId)) {
            seenChatIds.add(msgId)
            if (seenChatIds.size > 80) {
              const first = seenChatIds.values().next().value
              seenChatIds.delete(first)
            }
            const author = (last.querySelector('#author-name')?.textContent || '').trim()
            const text = (last.querySelector('#message')?.textContent || '').replace(/\s+/g, ' ').trim()
            if (text.length >= 2) {
              lastChatSentMs = now
              const v = videoEl || findPrimaryVideo()
              const mediaPosMs = v && Number.isFinite(v.currentTime) ? Math.max(0, Math.round(v.currentTime * 1000)) : 0
              safeSend({
                target: 'background',
                packet: {
                  type: 'caption_or_chat',
                  kind: 'chat',
                  author: author || undefined,
                  text,
                  mediaPosMs,
                  wallMs: now,
                },
              })
            }
          }
        }
      } catch {}
    }
  }

  function extractVideoId(href = location.href) {
    try {
      const u = new URL(href)
      if (u.searchParams.get('v')) return u.searchParams.get('v')
      const m = u.pathname.match(/^\/(?:shorts|live|embed)\/([^/?#]+)/i)
      return m ? m[1] : ''
    } catch {
      return ''
    }
  }

  function parseChaptersFromText(descText) {
    const out = []
    const re = /^\s*(\d{1,2}:)?(\d{1,2}):(\d{2})\s+(.{2,70})$/gm
    let m
    while ((m = re.exec(descText)) && out.length < 40) {
      const hrs = m[1] ? Number(m[1].replace(':', '')) : 0
      const mins = Number(m[2])
      const secs = Number(m[3])
      const startMs = ((hrs * 60 + mins) * 60 + secs) * 1000
      const title = m[4].replace(/^[-–—·•\s]+/, '').trim()
      if (title) out.push({ startMs, title })
    }
    return out
  }

  function extractCaptionTracksFromText(txt, expectedVid) {
    if (!txt || !txt.includes('"captionTracks"')) return []
    if (expectedVid && !txt.includes(`"videoId":"${expectedVid}"`)) return []
    const m = txt.match(/"captionTracks"\s*:\s*(\[[\s\S]*?\])\s*,\s*"audioTracks"/)
    if (!m) return []
    try {
      const parsed = JSON.parse(m[1])
      return Array.isArray(parsed) ? parsed : []
    } catch {
      return []
    }
  }

  async function readCaptionTracksFromPage(expectedVid) {
    try {
      const pr = window.ytInitialPlayerResponse
      const prVid = pr?.videoDetails?.videoId || ''
      if ((!expectedVid || prVid === expectedVid) && pr?.captions?.playerCaptionsTracklistRenderer?.captionTracks) {
        return pr.captions.playerCaptionsTracklistRenderer.captionTracks
      }
      const scripts = Array.from(document.querySelectorAll('script'))
      for (const sc of scripts) {
        const tracks = extractCaptionTracksFromText(sc.textContent || '', expectedVid)
        if (tracks.length) return tracks
      }
      // SPA navigation fallback: script tags still hold the previous video's JSON after `yt-navigate-finish`!
      if (expectedVid) {
        const htmlResp = await fetch(`https://www.youtube.com/watch?v=${encodeURIComponent(expectedVid)}`, { credentials: 'include' })
        if (htmlResp.ok) {
          const html = await htmlResp.text()
          const tracks = extractCaptionTracksFromText(html, expectedVid)
          if (tracks.length) return tracks
        }
      }
    } catch {}
    return []
  }

  async function sendVodIndexOnce() {
    if (!active || !isWatchableUrl() || detectYouTubeAd()) return
    const v = videoEl || findPrimaryVideo()
    if (!v || v.readyState < 1 || detectYouTubeLive(v)) return
    const vid = extractVideoId(location.href)
    if (!vid || vid === lastVodIndexedId) return
    lastVodIndexedId = vid

    const descEl =
      document.querySelector('#description-inline-expander yt-attributed-string') ||
      document.querySelector('ytd-text-inline-expander#description-inline-expander')
    const rawDesc = (descEl?.textContent || '').replace(/\s+\n/g, '\n').trim()
    const description = rawDesc.replace(/\s+/g, ' ').slice(0, 600)
    const chapters = parseChaptersFromText(rawDesc)
    const segments = []

    const tracks = await readCaptionTracksFromPage(vid)
    const pickedTrack =
      tracks.find(t => t.languageCode === 'ko' && t.kind !== 'asr') ||
      tracks.find(t => t.languageCode === 'ko') ||
      tracks[0]
    if (pickedTrack?.baseUrl) {
      try {
        const url = new URL(pickedTrack.baseUrl)
        url.searchParams.set('fmt', 'json3')
        const resp = await fetch(url.toString(), { credentials: 'include' })
        if (resp.ok) {
          const data = await resp.json()
          let totalChars = 0
          for (const ev of data?.events || []) {
            if (!Array.isArray(ev.segs)) continue
            const text = ev.segs.map(s => s.utf8 || '').join('').replace(/\s+/g, ' ').trim()
            if (text.length < 2) continue
            segments.push({ startMs: Number(ev.tStartMs || 0), text: text.slice(0, 180) })
            totalChars += text.length
            if (segments.length >= 8000 || totalChars >= 360000) break
          }
        }
      } catch {}
    }

    if (!active || vid !== extractVideoId(location.href) || detectYouTubeAd()) return
    safeSend({
      target: 'background',
      packet: {
        type: 'vod_index',
        videoId: vid,
        url: location.href,
        title: readTitle(),
        channel: readChannel(),
        description,
        chapters,
        segments,
        wallMs: Date.now(),
      },
    })
  }

  function startCapture() {
    if (active) return
    active = true
    lastHref = location.href
    lastVodIndexedId = ''
    prevDiffLuma = null
    canvasTainted = false
    attachVideoListeners(findPrimaryVideo())
    pushMediaState()
    setTimeout(() => { void sendVodIndexOnce() }, 1200)

    if (captionObserver) captionObserver.disconnect()
    captionObserver = new MutationObserver(() => pollCaptionsAndChat())
    captionObserver.observe(document.body, { childList: true, subtree: true, characterData: true })

    clearInterval(frameTimer)
    frameTimer = setInterval(() => {
      captureVideoFrameTick()
      void sendVodIndexOnce()
      pollCaptionsAndChat()
    }, FRAME_INTERVAL_MS)

    clearInterval(heartbeatTimer)
    heartbeatTimer = setInterval(pushMediaState, HEARTBEAT_MS)
  }

  function stopCapture() {
    active = false
    clearInterval(frameTimer)
    clearInterval(heartbeatTimer)
    clearTimeout(captionDebounceTimer)
    frameTimer = null
    heartbeatTimer = null
    if (captionObserver) {
      captionObserver.disconnect()
      captionObserver = null
    }
    attachVideoListeners(null)
  }

  window.addEventListener('yt-navigate-finish', () => {
    if (active) {
      prevDiffLuma = null
      lastCaptionRaw = ''
      lastCaptionSent = ''
      lastVodIndexedId = ''
      attachVideoListeners(findPrimaryVideo())
      pushMediaState()
      setTimeout(() => { void sendVodIndexOnce() }, 1200)
    }
  })

  chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
    if (msg?.command === 'request_frame' && active && msg.requestId) {
      captureVideoFrameTick(msg)
      sendResponse({ ok: true })
      return true
    }
    if (msg?.command === 'start_capture') {
      startCapture()
      sendResponse({ ok: true, state: buildMediaStatePacket() })
      return true
    }
    if (msg?.command === 'stop_capture') {
      stopCapture()
      sendResponse({ ok: true })
      return true
    }
    if (msg?.command === 'probe_state') {
      sendResponse({ ok: true, active, state: buildMediaStatePacket() })
      return true
    }
    return false
  })
})()
