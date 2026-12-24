'use strict'

/**
 * AIRI Companion Bridge — Persistent Offscreen Document
 *
 * Keeps WebSocket (`ws://127.0.0.1:9935/ingest`) alive independent of MV3 Service Worker sleep,
 * handles separately permitted tab-region capture for unprotected video, and streams 16kHz mono PCM16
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

// Optional tabCapture media pipeline (live audio and opt-in video crop)
let tabStream = null
let tabVideoEl = null
let audioCtx = null
let audioProcessor = null
let audioCaptureEnabled = false
let latestMedia = null
let pendingIndex = null
let captureEpoch = 0
let shareId = ''
let binaryJpeg = false
let wantAdaptive = false
let allowAdaptive = false
let cropAllowed = false
let mediaSession = 0
let cropBusy = false

function setVideoEnabled(enabled) {
  for (const track of tabStream?.getVideoTracks() || []) track.enabled = enabled
}

function liveCapture() {
  return Boolean(latestMedia?.isLive && latestMedia.playerReady && !latestMedia.isAd && !latestMedia.paused && !latestMedia.protectedVideo)
}
let pcmBucket = []
let pcmBucketStartMs = 0

let cropper = null

function reportStatus(extra = {}) {
  chrome.runtime.sendMessage({
    target: 'background', shareId,
    wsStatus: {
      connected: Boolean(ws && ws.readyState === WebSocket.OPEN && wsAuthenticated),
      adaptiveVod:wsAuthenticated && allowAdaptive,
      audioCaptureEnabled,
      hasTabStream: Boolean(tabStream),
      hasAudio: !!tabStream?.getAudioTracks().length,
      ...extra,
    },
  }).catch(() => {})
}

function sendPacket(packet) {
  if (!ws || ws.readyState !== WebSocket.OPEN || !wsAuthenticated) return false
  try {
    if (packet.type==='video_frame') {
      if (!matches(packet) || !latestMedia.playerReady || latestMedia.isAd || latestMedia.protectedVideo) return false
      if (packet.adaptiveSample) {
        if (!allowAdaptive || !latestMedia.adaptiveVod || packet.requestId || latestMedia.isLive || latestMedia.paused) return false
      } else if (packet.requestId ? latestMedia.isLive : !liveCapture()) return false
      if (!packet.requestId && ws.bufferedAmount>512*1024) return false
      if (packet.jpeg instanceof ArrayBuffer) {
        if (binaryJpeg) {
          ws.send(AiriFrames.envelope(packet))
          return true
        }
        const {jpeg,...rest}=packet
        packet={...rest,jpegBase64:AiriFrames.base64(new Uint8Array(jpeg))}
      }
    }
    ws.send(JSON.stringify(packet))
    return true
  } catch {
    return false
  }
}

function matches(packet) {
  return latestMedia && packet.videoId===latestMedia.videoId && packet.frameEpoch===latestMedia.frameEpoch
}

function cleanupTabMedia() {
  mediaSession++
  captureEpoch++
  cropper=null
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

async function initTabStream(streamId,audioAllowed) {
  cleanupTabMedia()
  if (!streamId) return
  try {
    const session=mediaSession
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: audioAllowed && {
        mandatory: {
          chromeMediaSource: 'tab',
          chromeMediaSourceId: streamId,
        },
      },
      video: cropAllowed && {
        mandatory: {
          chromeMediaSource: 'tab',
          chromeMediaSourceId: streamId,
          maxWidth: 1280,
          maxHeight: 720,
          maxFrameRate: 2,
        },
      },
    })

    if (session!==mediaSession) {
      for (const track of stream.getTracks()) track.stop()
      return
    }
    tabStream=stream
    setVideoEnabled(false)
    if (cropAllowed) {
      tabVideoEl=document.createElement('video')
      tabVideoEl.muted=true
      tabVideoEl.srcObject=tabStream
      void tabVideoEl.play().catch(()=>{})
    }
    if (!audioAllowed) { reportStatus(); return }
    // Keep audio audible to the user's speakers (tabCapture mutes tab output unless routed back!)
    audioCtx = new AudioContext()
    if(audioCtx.state==='suspended')void audioCtx.resume().catch(()=>{})
    const source = audioCtx.createMediaStreamSource(tabStream)
    source.connect(audioCtx.destination)

    const proc = audioCtx.createScriptProcessor(4096, 1, 1)
    proc.onaudioprocess = ev => {
      if (!audioCaptureEnabled || !wsAuthenticated || !liveCapture() || session!==mediaSession) return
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

    reportStatus()
  } catch (err) {
    reportStatus({ error: `tabCapture 실패: ${String(err)}` })
  }
}

async function captureCroppedFallbackFrame(request) {
  const {rect,videoId,frameEpoch,requestId} = request
  const reject=reason=>{ if(requestId && matches(request)) sendPacket({type:'frame_error',requestId,reason}) }
  if (!cropAllowed || !tabVideoEl || !matches(request) || latestMedia.isAd || !latestMedia.playerReady ||
      latestMedia.protectedVideo || (requestId ? latestMedia.isLive : !liveCapture())) return reject('restricted')
  if (cropBusy) return reject('busy')
  const epoch=captureEpoch, v=tabVideoEl
  cropBusy=true
  setVideoEnabled(true)
  try {
    const fresh=await new Promise(resolve=>{
      const deadline=setTimeout(()=>resolve(false),1800)
      v.requestVideoFrameCallback(()=>{clearTimeout(deadline);resolve(true)})
    })
    if (!fresh || epoch!==captureEpoch || !matches(request)) return reject('timeout')
    const region={x:Math.round(rect.x*v.videoWidth),y:Math.round(rect.y*v.videoHeight),
      w:Math.round(rect.w*v.videoWidth),h:Math.round(rect.h*v.videoHeight)}
    if (region.x<0 || region.y<0 || region.w<1 || region.h<1 ||
        region.x+region.w>v.videoWidth || region.y+region.h>v.videoHeight) return reject('outside')
    const reader=cropper ||= new AiriFrames.FrameProvider()
    const packet=await reader.read(v,{region,binary:binaryJpeg})
    if (epoch!==captureEpoch || !matches(request)) return reject('stale')
    const delta=latestMedia.paused?0:Math.round((packet.wallMs-request.wallMs)*(latestMedia.playbackRate||1))
    sendPacket({...packet,videoId,frameEpoch,requestId,mediaPosMs:request.mediaPosMs+delta})
  } catch { reject('unavailable') }
  finally {
    if (v===tabVideoEl) setVideoEnabled(false)
    cropBusy=false
  }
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

  // A previous connection can still deliver queued events after its replacement opens.
  const socket = ws
  socket.addEventListener('open', () => {
    if (ws !== socket) return
    ws.send(JSON.stringify({
      type: 'hello',
      token: bridgeToken,
      protocolVersion: 3,shareId,adaptiveVod:wantAdaptive,
      client: 'airi-chrome-mv3',bridgeVersion:chrome.runtime.getManifest?.().version || '',
    }))
  })

  socket.addEventListener('message', ev => {
    if (ws !== socket) return
    let msg = null
    try { msg = JSON.parse(String(ev.data || '')) } catch { return }
    if (msg.type === 'hello_ack' && msg.ok) {
      binaryJpeg = msg.binaryJpeg===true
      allowAdaptive = wantAdaptive && msg.adaptiveVod===true
      reconnectAttempt = 0
      wsAuthenticated = true
      if (latestMedia) sendPacket({...latestMedia,seeked:false})
      if (pendingIndex) sendPacket(pendingIndex)
      reportStatus({ error: '' })
      clearInterval(pingTimer)
      pingTimer = setInterval(() => {
        sendPacket({ type: 'ping', tsMs: Date.now() })
      }, 15000)
      return
    }
    if (msg.type === 'request_frame' && wsAuthenticated && msg.requestId) {
      chrome.runtime.sendMessage({target:'background', command:'request_frame',shareId,frameEpoch:msg.frameEpoch,priority:msg.priority,reviewAtMs:msg.reviewAtMs,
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
      cleanupTabMedia()
      reportStatus({ error: '토큰 인증 실패 — AIRI 설정에서 최신 브리지 토큰을 복사해 주세요.' })
      try { ws.close() } catch {}
      return
    }
    if (msg.type === 'disconnect') {
      cleanupTabMedia()
      shouldStayConnected = false
      wsAuthenticated = false
      reportStatus({ error: msg.reason === 'replaced_by_new_connection' ? '다른 브리지 연결로 전환되었습니다.' : '호스트에서 토큰이 재발급되어 연결이 종료되었습니다.' })
      try { ws.close() } catch {}
    }
  })

  socket.addEventListener('close', () => {
    if (ws !== socket) return
    ws = null
    pcmBucket = []
    clearInterval(pingTimer)
    wsAuthenticated = false
    audioCaptureEnabled = false
    reportStatus()
    scheduleReconnect()
  })

  socket.addEventListener('error', () => {
    if (ws !== socket) return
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
  if (msg.command === 'probe_binary') {
    sendResponse({ok:msg.test instanceof ArrayBuffer && new Uint8Array(msg.test)[0]===42})
    return true
  }
  if (msg.command === 'connect') {
    shareId=msg.shareId || ''
    wantAdaptive=msg.adaptiveVod===true
    allowAdaptive=false
    cropAllowed=!!msg.cropAllowed
    latestMedia = null
    pendingIndex = null
    captureEpoch++
    cleanupTabMedia()
    bridgeToken = String(msg.token || '').trim()
    shouldStayConnected = true
    openSocket()
    if (msg.streamId) {
      void initTabStream(msg.streamId,!!msg.audioAllowed)
    }
    sendResponse({ ok: true })
    return true
  }
  if (msg.command === 'disconnect') {
    closeSocket()
    sendResponse({ ok: true })
    return true
  }
  if (shareId && msg.shareId!==shareId) { sendResponse({ok:false}); return true }
  if (msg.command === 'suspend') {
    captureEpoch++
    latestMedia=null
    pendingIndex=null
    pcmBucket=[]
    setVideoEnabled(false)
    sendPacket({type:'media_state',playerReady:false,paused:true})
    sendResponse({ok:true})
    return true
  }
  if (msg.command === 'send_packet' && msg.packet) {
    if (msg.packet.type === 'media_state') {
      if (!matches(msg.packet) || msg.packet.isAd || msg.packet.seeked) {
        captureEpoch++
        pendingIndex = null
      }
      if (!matches(msg.packet) || msg.packet.isAd || msg.packet.paused) pcmBucket=[]
      latestMedia = {...msg.packet, audioTrack:!!tabStream?.getAudioTracks().some(t=>t.readyState==='live'),
        audioContext:audioCtx?.state||'absent'}
      msg.packet=latestMedia
      if (!liveCapture() && !cropBusy) setVideoEnabled(false)
    }
    const ok = sendPacket(msg.packet)
    if (msg.packet.type === 'vod_index' && msg.packet.videoId===latestMedia?.videoId) pendingIndex = msg.packet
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
      hasAudio: !!tabStream?.getAudioTracks().length,
    })
    return true
  }
  return false
})
