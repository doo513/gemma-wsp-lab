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
let bridgeVersion = ''
let shouldStayConnected = false
let reconnectAttempt = 0
let reconnectTimer = null
let pingTimer = null
let helloTimer = null
let awaitingPong = false
let socketError = ''
let captureWarning = ''
let mediaAt = 0
const counts = () => ({frames:0,captions:0,audio:0,chats:0,backpressure:0})
let sent = counts()
let wsAuthenticated = false

// Optional tabCapture media pipeline (live audio and opt-in video crop)
let tabStream = null
let tabVideoEl = null
let audioCtx = null
let audioProcessor = null
let audioCaptureEnabled = false
let latestMedia = null
let deltaSupported=false, sentMedia=null, localChat=false
// Always retain a complete state for reconnects. Only acknowledge a patch
// locally once the socket has accepted it, including explicit clears.
function mediaPatch(next,prior){
  if (!prior || prior.videoId!==next.videoId || prior.frameEpoch!==next.frameEpoch ||
      prior.url!==next.url || prior.isLive!==next.isLive || prior.shareId!==next.shareId) return next
  const patch={...next,domPatch:true}
  for(const key of ['title','channel','chapter'])if(next[key]===prior[key])delete patch[key]
  return patch
}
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

function statusSnapshot(){
  const connected=Boolean(ws && ws.readyState===WebSocket.OPEN && wsAuthenticated)
  return {
    connected, liveChat:connected && localChat, adaptiveVod:connected && allowAdaptive,
    phase:connected?'connected':!shouldStayConnected?'stopped':reconnectAttempt?'retrying':'connecting',
    error:socketError, captureWarning, audioCaptureEnabled,
    hasTabStream:!!tabStream,
    hasAudio:!!tabStream?.getAudioTracks().some(t=>t.readyState==='live'),
    audioContext:audioCtx?.state||'absent',
    mediaAt, sent:{...sent}
  }
}

function reportStatus(extra = {}) {
  if(Object.hasOwn(extra,'error'))socketError=extra.error
  chrome.runtime.sendMessage({target:'background',shareId,wsStatus:statusSnapshot()}).catch(()=>{})
}

function sendPacket(packet) {
  if (!ws || ws.readyState !== WebSocket.OPEN || !wsAuthenticated) return false
  try {
    if (packet.type==='media_state' && deltaSupported) {
      ws.send(JSON.stringify(mediaPatch(packet,sentMedia)))
      sentMedia=packet
      return true
    }
    if (packet.type==='live_chat' && (!localChat || !liveCapture() || !matches(packet)))return false
    if (packet.type==='caption_or_chat' && (!matches(packet) || latestMedia.isAd || !latestMedia.playerReady))return false
    if (packet.type==='vod_index' && (packet.videoId!==latestMedia?.videoId || latestMedia.isLive || latestMedia.isAd))return false
    if (['live_chat','audio_pcm','video_frame'].includes(packet.type) && !packet.requestId && ws.bufferedAmount>512*1024) {
      sent.backpressure++
      return false
    }
    if (packet.type==='video_frame') {
      if (!matches(packet) || !latestMedia.playerReady || latestMedia.isAd || latestMedia.protectedVideo) return false
      if (packet.adaptiveSample) {
        if (!allowAdaptive || !latestMedia.adaptiveVod || packet.requestId || latestMedia.isLive || latestMedia.paused) return false
      } else if (packet.requestId ? latestMedia.isLive : !liveCapture()) return false
      if (packet.jpeg instanceof ArrayBuffer) {
        if (binaryJpeg) {
          ws.send(AiriFrames.envelope(packet))
          sent.frames++
          return true
        }
        const {jpeg,...rest}=packet
        packet={...rest,jpegBase64:AiriFrames.base64(new Uint8Array(jpeg))}
      }
    }
    ws.send(JSON.stringify(packet))
    if(packet.type==='video_frame')sent.frames++
    if(packet.type==='caption_or_chat' && packet.kind==='caption')sent.captions++
    if(packet.type==='audio_pcm')sent.audio++
    if(packet.type==='live_chat')sent.chats+=packet.lines.length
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
  const session=mediaSession
  try {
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
    for(const track of stream.getTracks()){
      track.addEventListener('ended',()=>{
        if(session!==mediaSession || stream!==tabStream)return
        if(track.kind==='audio')pcmBucket=[]
        captureWarning=track.kind==='audio' ? '탭 오디오가 종료됐습니다. 소리를 받으려면 다시 연결해 주세요.' :
          '탭 영상 캡처가 종료됐습니다. 직접 읽을 수 있는 화면만 사용합니다.'
        reportStatus()
      },{once:true})
    }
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
    audioCtx.onstatechange=()=>{if(session===mediaSession)reportStatus()}
    if(audioCtx.state==='suspended')void audioCtx.resume().catch(()=>{if(session===mediaSession)reportStatus()})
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
    if(session!==mediaSession)return
    cleanupTabMedia()
    captureWarning='탭 캡처를 시작하지 못했습니다. 브라우저에서 영상과 자막을 직접 읽는 기능은 계속 사용합니다.'
    reportStatus()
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

function clearHeartbeat(){
  clearTimeout(helloTimer)
  clearInterval(pingTimer)
  awaitingPong=false
}
function lost(socket,reason){
  if(ws!==socket)return
  ws=null
  clearHeartbeat()
  wsAuthenticated=false
  audioCaptureEnabled=false
  pcmBucket=[]
  try{socket.close()}catch{}
  scheduleReconnect()
  reportStatus({error:reason || socketError})
}
function openSocket() {
  clearTimeout(reconnectTimer)
  clearHeartbeat()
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
    reportStatus({error:'로컬 브리지 소켓을 시작하지 못했습니다.'})
    scheduleReconnect()
    return
  }

  // A previous connection can still deliver queued events after its replacement opens.
  const socket = ws
  helloTimer=setTimeout(()=>{
    if(socket===ws && !wsAuthenticated)lost(socket,'AIRI의 연결 응답이 늦어 다시 시도합니다.')
  },6500)
  socket.addEventListener('open', () => {
    if (ws !== socket) return
    ws.send(JSON.stringify({
      type: 'hello',
      token: bridgeToken,
      protocolVersion: 3,shareId,adaptiveVod:wantAdaptive,
      client: 'airi-chrome-mv3',bridgeVersion,
    }))
  })

  socket.addEventListener('message', ev => {
    if (ws !== socket) return
    let msg = null
    try { msg = JSON.parse(String(ev.data || '')) } catch { return }
    if (msg.type === 'pong' && wsAuthenticated){awaitingPong=false;return}
    if (msg.type === 'hello_ack' && msg.ok) {
      clearHeartbeat()
      deltaSupported=msg.domPatch===true
      localChat=msg.liveChat===true
      sentMedia=null
      binaryJpeg = msg.binaryJpeg===true
      allowAdaptive = wantAdaptive && msg.adaptiveVod===true
      reconnectAttempt = 0
      wsAuthenticated = true
      if (latestMedia && Date.now()-mediaAt<8500) {
        sendPacket({...latestMedia,seeked:false})
        if(pendingIndex)sendPacket(pendingIndex)
      }
      reportStatus({ error: '' })
      clearInterval(pingTimer)
      pingTimer = setInterval(() => {
        if(socket!==ws)return
        if(awaitingPong || !sendPacket({type:'ping',tsMs:Date.now()})) {
          lost(socket,'AIRI 응답이 끊겨 다시 연결합니다.')
          return
        }
        awaitingPong=true
      }, 15000)
      return
    }
    if (msg.type === 'request_frame' && wsAuthenticated && msg.requestId) {
      chrome.runtime.sendMessage({target:'background', command:'request_frame',shareId,frameEpoch:msg.frameEpoch,priority:msg.priority,reviewAtMs:msg.reviewAtMs,
        requestId:msg.requestId, videoId:msg.videoId}).catch(()=>{})
      return
    }
    if (msg.type === 'control' && wsAuthenticated) {
      audioCaptureEnabled = Boolean(msg.audioCapture)
      if (!audioCaptureEnabled) pcmBucket = []
      reportStatus()
      return
    }
    if (msg.type === 'error' && msg.code === 'unauthorized') {
      closeSocket('토큰 인증 실패 · AIRI 설정에서 최신 브리지 토큰을 복사해 주세요.')
      return
    }
    if (msg.type === 'disconnect') {
      closeSocket(msg.reason==='replaced_by_new_connection'
        ? '다른 브리지 연결로 전환되었습니다.'
        : '호스트에서 토큰이 재발급되어 연결이 종료되었습니다.')
    }
  })

  socket.addEventListener('close', () => {
    lost(socket,shouldStayConnected ? '로컬 AIRI 연결이 끊겨 다시 시도합니다.' : socketError)
  })

  socket.addEventListener('error', () => {
    if (ws !== socket) return
    reportStatus({ error: '로컬 AIRI Companion(ws://127.0.0.1:9935)에 연결할 수 없습니다.' })
  })
}

function closeSocket(reason='') {
  shouldStayConnected = false
  clearTimeout(reconnectTimer)
  clearHeartbeat()
  wsAuthenticated = false
  if (ws) {
    try { ws.close() } catch {}
    ws = null
  }
  cleanupTabMedia()
  latestMedia=sentMedia=pendingIndex=null
  bridgeToken=''
  captureWarning=''
  mediaAt=0
  sent=counts()
  reportStatus({error:reason})
  if(!reason)shareId=''
}

chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (msg?.target !== 'offscreen') return false
  if (msg.command === 'probe_binary') {
    sendResponse({ok:msg.test instanceof ArrayBuffer && new Uint8Array(msg.test)[0]===42})
    return true
  }
  if (msg.command === 'connect') {
    shareId=msg.shareId || ''
    bridgeVersion=msg.bridgeVersion || chrome.runtime.getManifest?.().version || ''
    localChat=false
    sentMedia=null
    reconnectAttempt=0
    captureWarning=socketError=''
    mediaAt=0
    sent=counts()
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
  if (msg.command === 'disconnect' && msg.shareId && msg.shareId!==shareId){sendResponse({ok:false});return true}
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
    if(!shouldStayConnected){sendResponse({ok:false});return true}
    if (msg.packet.type === 'media_state') {
      mediaAt=Date.now()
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
    sendResponse({...statusSnapshot(),mediaState:latestMedia})
    return true
  }
  return false
})
