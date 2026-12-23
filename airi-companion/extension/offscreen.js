'use strict'

/**
 * AIRI Companion Bridge — Persistent Offscreen Document
 *
 * Keeps WebSocket (`ws://127.0.0.1:9935/ingest`) alive independent of MV3 Service Worker sleep,
 * handles optional `tabCapture` video crop fallback (CORS/DRM), and streams 16kHz mono PCM16
 * ONLY when host explicitly sends `{ type: "control", audioCapture: true }`.
 */

const WS_URL = 'ws://127.0.0.1:9935/ingest'

let ws = null
let bridgeToken = ''
let shouldStayConnected = false
let reconnectAttempt = 0
let reconnectTimer = null
let pingTimer = null
let wsAuthenticated = false

// Optional tabCapture media pipeline (audio fallback + DRM video crop fallback)
let tabStream = null
let tabVideoEl = null
let audioCtx = null
let audioProcessor = null
let audioCaptureEnabled = false
let latestMedia = null
let pendingIndex = null
let captureEpoch = 0

function setVideoEnabled(enabled) {
  for (const track of tabStream?.getVideoTracks() || []) track.enabled = enabled
}

function liveCapture() {
  return Boolean(latestMedia?.isLive && !latestMedia.isAd && !latestMedia.paused)
}
let pcmBucket = []
let pcmBucketStartMs = 0

const cropCanvas = document.createElement('canvas')
const cropCtx = cropCanvas.getContext('2d')

function reportStatus(extra = {}) {
  chrome.runtime.sendMessage({
    target: 'background',
    wsStatus: {
      connected: Boolean(ws && ws.readyState === WebSocket.OPEN && wsAuthenticated),
      audioCaptureEnabled,
      hasTabStream: Boolean(tabStream),
      ...extra,
    },
  }).catch(() => {})
}

function sendPacket(packet) {
  if (!ws || ws.readyState !== WebSocket.OPEN || !wsAuthenticated) return false
  try {
    ws.send(JSON.stringify(packet))
    return true
  } catch {
    return false
  }
}

function cleanupTabMedia() {
  audioCaptureEnabled = false
  pcmBucket = []
  if (audioProcessor) {
    try { audioProcessor.disconnect() } catch {}
    audioProcessor = null
  }
  if (audioCtx) {
    try { void audioCtx.close() } catch {}
    audioCtx = null
  }
  if (tabVideoEl) {
    try { tabVideoEl.srcObject = null } catch {}
    tabVideoEl = null
  }
  if (tabStream) {
    for (const track of tabStream.getTracks()) {
      try { track.stop() } catch {}
    }
    tabStream = null
  }
}

function downsampleTo16kInt16(float32, inputSampleRate) {
  if (!float32.length) return new Int16Array(0)
  const ratio = inputSampleRate / 16000
  const outLen = Math.max(1, Math.floor(float32.length / ratio))
  const out = new Int16Array(outLen)
  for (let i = 0; i < outLen; i += 1) {
    const start = Math.floor(i * ratio)
    const end = Math.min(float32.length, Math.floor((i + 1) * ratio))
    let sum = 0
    let count = 0
    for (let j = start; j < end; j += 1) {
      sum += float32[j]
      count += 1
    }
    const sample = Math.max(-1, Math.min(1, count ? sum / count : float32[start] || 0))
    out[i] = sample < 0 ? Math.round(sample * 32768) : Math.round(sample * 32767)
  }
  return out
}

function int16ArrayToBase64(chunks) {
  let totalSamples = 0
  for (const c of chunks) totalSamples += c.length
  const bytes = new Uint8Array(totalSamples * 2)
  const view = new DataView(bytes.buffer)
  let offset = 0
  for (const c of chunks) {
    for (let i = 0; i < c.length; i += 1) {
      view.setInt16(offset, c[i], true)
      offset += 2
    }
  }
  let binary = ''
  const stride = 0x8000
  for (let i = 0; i < bytes.length; i += stride) {
    binary += String.fromCharCode(...bytes.subarray(i, i + stride))
  }
  return btoa(binary)
}

async function initTabStream(streamId) {
  cleanupTabMedia()
  if (!streamId) return
  try {
    tabStream = await navigator.mediaDevices.getUserMedia({
      audio: {
        mandatory: {
          chromeMediaSource: 'tab',
          chromeMediaSourceId: streamId,
        },
      },
      video: {
        mandatory: {
          chromeMediaSource: 'tab',
          chromeMediaSourceId: streamId,
          maxWidth: 1280,
          maxHeight: 720,
          maxFrameRate: 2,
        },
      },
    })

    setVideoEnabled(liveCapture())
    // Keep audio audible to the user's speakers (tabCapture mutes tab output unless routed back!)
    audioCtx = new AudioContext()
    const source = audioCtx.createMediaStreamSource(tabStream)
    source.connect(audioCtx.destination)

    const proc = audioCtx.createScriptProcessor(4096, 1, 1)
    proc.onaudioprocess = ev => {
      if (!audioCaptureEnabled || !wsAuthenticated) return
      const input = ev.inputBuffer.getChannelData(0)
      const down = downsampleTo16kInt16(input, audioCtx.sampleRate)
      if (!pcmBucket.length) pcmBucketStartMs = Date.now()
      pcmBucket.push(down)
      let samples = 0
      for (const c of pcmBucket) samples += c.length
      // Send ~1.5s chunks (24,000 samples @ 16kHz)
      if (samples >= 24000) {
        const b64 = int16ArrayToBase64(pcmBucket)
        const startMs = pcmBucketStartMs
        const endMs = Date.now()
        pcmBucket = []
        sendPacket({
          type: 'audio_pcm',
          pcm16kBase64: b64,
          startMs,
          endMs,
        })
      }
    }
    // Silent gain sink so ScriptProcessor keeps firing without duplicating speaker audio
    const silentGain = audioCtx.createGain()
    silentGain.gain.value = 0
    source.connect(proc)
    proc.connect(silentGain)
    silentGain.connect(audioCtx.destination)
    audioProcessor = proc

    tabVideoEl = document.createElement('video')
    tabVideoEl.muted = true
    tabVideoEl.srcObject = tabStream
    await tabVideoEl.play().catch(() => {})
    reportStatus()
  } catch (err) {
    reportStatus({ error: `tabCapture 실패: ${String(err)}` })
  }
}

async function captureCroppedFallbackFrame({ rect, mediaPosMs, wallMs, videoId, requestId }) {
  if (!tabVideoEl || latestMedia?.isAd || (!requestId && !liveCapture())) return
  if (requestId && !liveCapture()) {
    const epoch = ++captureEpoch
    setVideoEnabled(true)
    try {
      const fresh = await new Promise(resolve => {
        const deadline = setTimeout(() => resolve(false), 1800)
        tabVideoEl.requestVideoFrameCallback(() => { clearTimeout(deadline); resolve(true) })
      })
      if (fresh && epoch === captureEpoch && !latestMedia?.isAd) emitCrop({ rect, mediaPosMs, wallMs, videoId, requestId })
    } finally {
      if (epoch === captureEpoch) setVideoEnabled(liveCapture())
    }
    return
  }
  emitCrop({ rect, mediaPosMs, wallMs, videoId, requestId })
}

function emitCrop({ rect, mediaPosMs, wallMs, videoId, requestId }) {
  if (!tabVideoEl || !tabVideoEl.videoWidth || !tabVideoEl.videoHeight || !cropCtx) return
  const vw = tabVideoEl.videoWidth
  const vh = tabVideoEl.videoHeight
  const sx = Math.max(0, Math.round(rect.x * vw))
  const sy = Math.max(0, Math.round(rect.y * vh))
  const sw = Math.max(32, Math.min(vw - sx, Math.round(rect.w * vw)))
  const sh = Math.max(32, Math.min(vh - sy, Math.round(rect.h * vh)))
  const scale = Math.min(1, 1024 / Math.max(sw, sh))
  const tw = Math.max(64, Math.round(sw * scale))
  const th = Math.max(64, Math.round(sh * scale))
  cropCanvas.width = tw
  cropCanvas.height = th
  cropCtx.drawImage(tabVideoEl, sx, sy, sw, sh, 0, 0, tw, th)
  const dataUrl = cropCanvas.toDataURL('image/jpeg', 0.78)
  const jpegBase64 = dataUrl.split('base64,')[1] || ''
  if (!jpegBase64) return
  sendPacket({
    type: 'video_frame', videoId, requestId,
    jpegBase64,
    width: tw,
    height: th,
    mediaPosMs,
    wallMs,
    sceneCut: false,
  })
}

function scheduleReconnect() {
  if (!shouldStayConnected) return
  clearTimeout(reconnectTimer)
  const delay = Math.min(8000, 1000 * Math.pow(2, reconnectAttempt))
  reconnectAttempt = Math.min(reconnectAttempt + 1, 4)
  reconnectTimer = setTimeout(() => {
    if (shouldStayConnected) openSocket()
  }, delay)
}

function openSocket() {
  clearTimeout(reconnectTimer)
  clearInterval(pingTimer)
  wsAuthenticated = false
  if (ws) {
    try { ws.close() } catch {}
    ws = null
  }
  if (!bridgeToken) {
    reportStatus({ error: 'AIRI 브리지 토큰이 비어 있습니다.' })
    return
  }

  try {
    ws = new WebSocket(WS_URL)
  } catch (err) {
    reportStatus({ error: String(err) })
    scheduleReconnect()
    return
  }

  ws.addEventListener('open', () => {
    reconnectAttempt = 0
    ws.send(JSON.stringify({
      type: 'hello',
      token: bridgeToken,
      protocolVersion: 1,
      client: 'airi-chrome-mv3',
    }))
  })

  ws.addEventListener('message', ev => {
    let msg = null
    try { msg = JSON.parse(String(ev.data || '')) } catch { return }
    if (msg.type === 'hello_ack' && msg.ok) {
      wsAuthenticated = true
      if (latestMedia) sendPacket(latestMedia)
      if (pendingIndex && sendPacket(pendingIndex)) pendingIndex = null
      reportStatus({ error: '' })
      clearInterval(pingTimer)
      pingTimer = setInterval(() => {
        sendPacket({ type: 'ping', tsMs: Date.now() })
      }, 15000)
      return
    }
    if (msg.type === 'request_frame' && wsAuthenticated && msg.requestId) {
      chrome.runtime.sendMessage({target:'background', command:'request_frame',
        requestId:msg.requestId, videoId:msg.videoId}).catch(()=>{})
      return
    }
    if (msg.type === 'control') {
      audioCaptureEnabled = Boolean(msg.audioCapture)
      if (!audioCaptureEnabled) pcmBucket = []
      reportStatus()
      return
    }
    if (msg.type === 'error' && msg.code === 'unauthorized') {
      shouldStayConnected = false
      wsAuthenticated = false
      reportStatus({ error: '토큰 인증 실패 — AIRI 설정에서 최신 브리지 토큰을 복사해 주세요.' })
      try { ws.close() } catch {}
      return
    }
    if (msg.type === 'disconnect') {
      shouldStayConnected = false
      wsAuthenticated = false
      reportStatus({ error: '호스트에서 토큰이 재발급되어 연결이 종료되었습니다.' })
      try { ws.close() } catch {}
    }
  })

  ws.addEventListener('close', () => {
    clearInterval(pingTimer)
    wsAuthenticated = false
    audioCaptureEnabled = false
    reportStatus()
    scheduleReconnect()
  })

  ws.addEventListener('error', () => {
    reportStatus({ error: '로컬 AIRI Companion(ws://127.0.0.1:9935)에 연결할 수 없습니다.' })
  })
}

function closeSocket() {
  shouldStayConnected = false
  clearTimeout(reconnectTimer)
  clearInterval(pingTimer)
  wsAuthenticated = false
  if (ws) {
    try { ws.close() } catch {}
    ws = null
  }
  cleanupTabMedia()
  reportStatus({ error: '' })
}

chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (msg?.target !== 'offscreen') return false
  if (msg.command === 'connect') {
    latestMedia = null
    pendingIndex = null
    captureEpoch++
    cleanupTabMedia()
    bridgeToken = String(msg.token || '').trim()
    shouldStayConnected = true
    openSocket()
    if (msg.streamId) {
      void initTabStream(msg.streamId)
    }
    sendResponse({ ok: true })
    return true
  }
  if (msg.command === 'disconnect') {
    closeSocket()
    sendResponse({ ok: true })
    return true
  }
  if (msg.command === 'send_packet' && msg.packet) {
    if (msg.packet.type === 'media_state') {
      if (latestMedia?.url !== msg.packet.url || msg.packet.isAd || msg.packet.seeked) {
        captureEpoch++
        pendingIndex = null
      }
      latestMedia = msg.packet
      setVideoEnabled(liveCapture())
    }
    const ok = sendPacket(msg.packet)
    if (!ok && msg.packet.type === 'vod_index') pendingIndex = msg.packet
    sendResponse({ ok })
    return true
  }
  if (msg.command === 'tab_crop_fallback' && msg.tabCropFallback) {
    captureCroppedFallbackFrame(msg.tabCropFallback)
    sendResponse({ ok: true })
    return true
  }
  if (msg.command === 'get_status') {
    sendResponse({
      connected: Boolean(ws && ws.readyState === WebSocket.OPEN && wsAuthenticated),
      audioCaptureEnabled,
      hasTabStream: Boolean(tabStream),
    })
    return true
  }
  return false
})
