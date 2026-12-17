'use strict'

import { EpisodeEngine, formatClock, formatLabel } from './episode-engine.mjs'
import { responderProfile } from './desktop-shell.mjs'

const $ = sel => document.querySelector(sel)
const invoke = window.__TAURI__?.core?.invoke
const listen = window.__TAURI__?.event?.listen
const profilePhoto = responderProfile(invoke)

const state = {
  settings: {
    baseUrl: 'http://127.0.0.1:9931/v1',
    model: 'unsloth/gemma-4-E4B-it-GGUF:Q4_K_M',
    mmprojPath: '',
    serverExecutable: 'llama-server.exe',
    loraPath: '',
    userProfile: [],
    voiceEnabled: false,
    companionTone: 'casual',
    proactiveEnabled: true,
    alwaysOnTop: false,
  },
  presets: [],
  diagnostics: null,
  messages: [],
  toneFloorIndex: 0,
  feedItems: [],
  connected: false,
  serverOwned: false,
  serverStarting: false,
  connectionError: '',
  busy: false,
  requestId: null,
  pendingBubble: null,
  speaking: false,
  attachment: null,
  share: null, // { token, window, pid, title, audioActive, timer, tickBusy, tickCount, lastPreviewSeq }
  proactiveBusy: false,
  manualCropActive: false,
  selectingCrop: false,
  cropDrag: null,
  monitorVisible: true,
  lastVisualTick: null,
  lastFinishedMeta: null,
}

const episode = new EpisodeEngine()
let toastTimer = null
let warmPromise = null
let diagTimer = null
let lastFocus = null

function toast(text) {
  const el = $('#toast')
  if (!el) return
  el.textContent = text
  el.hidden = false
  clearTimeout(toastTimer)
  toastTimer = setTimeout(() => { el.hidden = true }, 3800)
}

function escapeHtml(v) {
  return String(v || '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c])
}

function displayModel(raw = state.settings.model) {
  const m = String(raw || '')
  const tail = m.split(/[\\/]/).pop() || m
  return tail.replace(/-GGUF/i, '').replace(/\.gguf$/i, '').slice(0, 34)
}

let activeSpeechTurnId = 0
let activeUtterance = null

function stopSpeech() {
  activeSpeechTurnId += 1
  activeUtterance = null
  if ('speechSynthesis' in window) window.speechSynthesis.cancel()
  state.speaking = false
}

function speakText(text) {
  if (!state.settings.voiceEnabled || !('speechSynthesis' in window)) return
  const clean = String(text || '').replace(/[*_`#[\]()]/g, '').trim()
  if (!clean) return
  const turnId = ++activeSpeechTurnId
  window.speechSynthesis.cancel()
  const u = new SpeechSynthesisUtterance(clean)
  u.lang = 'ko-KR'
  u.rate = 1.06
  u.onstart = () => {
    if (turnId !== activeSpeechTurnId) return
    state.speaking = true
  }
  u.onend = () => {
    if (turnId !== activeSpeechTurnId) return
    activeUtterance = null
    state.speaking = false
  }
  u.onerror = () => {
    if (turnId !== activeSpeechTurnId) return
    activeUtterance = null
    state.speaking = false
  }
  activeUtterance = u
  window.speechSynthesis.speak(u)
}

function pushFeed(kind, text) {
  const clean = String(text || '').trim()
  if (!clean) return
  const clock = formatClock(episode.current?.positionMs || 0)
  state.feedItems.push({ kind, clock, text: clean.slice(0, 140) })
  if (state.feedItems.length > 48) state.feedItems.shift()
  renderFeed()
}

function renderFeed() {
  const box = $('#sensing-feed')
  if (!box) return
  if (!state.feedItems.length) {
    box.innerHTML = '<div class="feed-empty">화면 공유를 시작하면 실시간 인식 로그가 여기에 표시됩니다.</div>'
    return
  }
  const tagLabel = { caption: '자막', speech: '음성', ocr: 'OCR', cut: '화면' }
  box.innerHTML = state.feedItems.slice(-30).map(item =>
    `<div class="feed-item"><span class="feed-tag ${item.kind}">${tagLabel[item.kind] || item.kind}</span><span class="feed-text"><span class="hint">${item.clock}</span> ${escapeHtml(item.text)}</span></div>`
  ).join('')
  box.scrollTop = box.scrollHeight
}

function addMessageNode(role, content, { streaming = false, error = false, meta = '' } = {}) {
  const box = $('#messages')
  const empty = box.querySelector('.welcome-empty')
  if (empty) empty.remove()

  const wrap = document.createElement('div')
  wrap.className = `message ${role}`
  const body = document.createElement('div')
  body.className = 'message-body'
  const bubble = document.createElement('div')
  bubble.className = 'bubble'
  bubble.textContent = content
  if (error) bubble.style.color = '#b54036'
  body.append(bubble)

  if (meta) {
    const m = document.createElement('span')
    m.className = 'msg-meta'
    m.textContent = meta
    body.append(m)
  }

  if (role === 'assistant') {
    const avatar = document.createElement('span')
    avatar.className = 'avatar'
    avatar.setAttribute('aria-hidden', 'true')
    wrap.append(avatar, body)
  } else {
    wrap.append(body)
  }

  box.append(wrap)
  box.scrollTop = box.scrollHeight
  if (streaming) state.pendingBubble = bubble
  return { bubble, body }
}

function renderAllMessages() {
  const box = $('#messages')
  box.innerHTML = ''
  if (!state.messages.length) {
    box.innerHTML =
      '<div class="welcome-empty">' +
      '<h2>AIRI Companion v2 준비됨</h2>' +
      '<p>왼쪽에서 함께 볼 창을 선택하면 <strong>전체 창 100%(1280px 2컷) 또는 수동 고정 영역 + 네이티브 원음 + OpenJarvis 계층 기억</strong>으로 친구처럼 대화합니다. 답변 도중 새 메시지를 보내도 즉시 끼어들기(Barge-in)가 동작합니다.</p>' +
      '</div>'
    return
  }
  for (const m of state.messages) {
    addMessageNode(m.role, typeof m.content === 'string' ? m.content : String(m.content || ''))
  }
}

function updateStatusUi() {
  const dot = $('#input-status')
  const pillText = $('#model-pill-text')
  if (dot) dot.dataset.connected = String(state.connected)
  if (pillText) {
    pillText.textContent = state.connected
      ? `${displayModel()} · 준비됨`
      : (state.serverStarting ? `${displayModel()} 로딩 중…` : '모델 미연결')
  }

  const vramPill = $('#vram-pill')
  if (vramPill) {
    const d = state.diagnostics
    if (d && d.vramUsedMib != null && d.vramTotalMib != null) {
      const usedGb = (d.vramUsedMib / 1024).toFixed(1)
      const totalGb = (d.vramTotalMib / 1024).toFixed(1)
      vramPill.textContent = `VRAM ${usedGb} / ${totalGb} GB`
      vramPill.title = `${d.gpuName || 'GPU'} · mmproj: ${d.mmprojResolved}`
    } else {
      vramPill.textContent = 'GPU 대기'
    }
  }

  const hint = $('#connect-hint')
  if (hint) {
    hint.hidden = state.connected || state.serverStarting
    const p = hint.querySelector('p')
    if (p) p.textContent = state.connectionError || `로컬 멀티모달(${displayModel()}) 서버를 시작해 주세요.`
  }

  const shareBtn = $('#quick-share')
  const shareLabel = $('#share-label')
  const liveControls = $('#share-live-controls')
  const active = Boolean(state.share)
  if (shareBtn) shareBtn.classList.toggle('active', active)
  if (shareLabel) shareLabel.textContent = active ? '공유 중' : '화면 공유'
  if (liveControls) {
    liveControls.hidden = !active
    const audioBtn = liveControls.querySelector('[data-action="toggle-share-audio"]')
    if (audioBtn) {
      audioBtn.textContent = !state.share?.audioActive
        ? '소리 OFF'
        : (state.share.audioScope === 'system' ? 'PC 소리 ON' : '앱 소리 ON')
    }
    const cropBtn = $('#crop-toggle-btn')
    if (cropBtn) {
      cropBtn.classList.toggle('active', state.manualCropActive || state.selectingCrop)
      cropBtn.textContent = state.selectingCrop
        ? '영역 취소'
        : (state.manualCropActive ? '전체 복귀' : '영역 지정')
    }
  }
  if ($('#crop-overlay')) {
    $('#crop-overlay').hidden = !active || !state.selectingCrop
  }

  const pinBtn = $('#pin-top-btn')
  if (pinBtn) {
    pinBtn.classList.toggle('pinned', Boolean(state.settings.alwaysOnTop))
    pinBtn.setAttribute('aria-pressed', String(Boolean(state.settings.alwaysOnTop)))
    pinBtn.textContent = state.settings.alwaysOnTop ? '항상 위 ON' : '항상 위'
  }

  const voiceBtn = $('#voice-toggle-button')
  if (voiceBtn) {
    voiceBtn.classList.toggle('active', Boolean(state.settings.voiceEnabled))
    voiceBtn.textContent = state.settings.voiceEnabled ? '음성 출력 ON' : '음성 출력 OFF'
  }
  const proBtn = $('#proactive-toggle-button')
  if (proBtn) {
    proBtn.classList.toggle('active', Boolean(state.settings.proactiveEnabled))
    proBtn.textContent = state.settings.proactiveEnabled ? '먼저 말하기 ON' : '먼저 말하기 OFF'
  }

  const ep = episode.current
  const fmtBadge = $('#episode-format-badge')
  const titleEl = $('#episode-title-text')
  const statPlay = $('#stat-playback')
  const statSrc = $('#stat-source')
  const statKf = $('#stat-keyframes')
  const statMotion = $('#stat-motion')

  if (!active) {
    if (fmtBadge) fmtBadge.textContent = '대기 중'
    if (titleEl) titleEl.textContent = ''
    if (statPlay) statPlay.textContent = '공유 안 함'
    if (statSrc) statSrc.textContent = '-'
    if (statKf) statKf.textContent = '0장 · 0줄'
    if (statMotion) statMotion.textContent = '대기'
    if ($('#live-preview-img')) $('#live-preview-img').hidden = true
    if ($('#preview-placeholder')) $('#preview-placeholder').hidden = false
  } else {
    if (fmtBadge) fmtBadge.textContent = formatLabel()
    if (titleEl) titleEl.textContent = ep?.title || state.share.title || ''
    const playGlyph = ep?.playbackStatus === 'paused' ? '⏸ 일시정지' : '▶ 재생 중'
    const clock = ep?.durationMs > 0
      ? `${formatClock(ep.positionMs)} / ${formatClock(ep.durationMs)}`
      : formatClock(ep?.positionMs || 0)
    if (statPlay) statPlay.textContent = `${playGlyph} · ${clock}`
    const srcs = ['1280px 2컷 + 원음']
    if (state.share.audioActive) srcs.push('15초+ Whisper')
    if (statSrc) statSrc.textContent = srcs.join(' · ')
    const vt = state.lastVisualTick
    if (statKf) {
      const mb = vt?.retainedImageBytes ? ` · ${(vt.retainedImageBytes / (1024 * 1024)).toFixed(1)}MB` : ''
      statKf.textContent = `프레임 ${vt?.keyframeCount ?? 0}장${mb} · 음성 ${episode.speechArchive.length}줄`
    }
    const mot = vt?.motion
    const cropTag = vt?.cropActive && vt.cropWidth && vt.cropHeight
      ? ` · 수동 고정 ${vt.cropWidth}×${vt.cropHeight}`
      : (vt?.cropWidth && vt?.cropHeight ? ` · 전체 ${vt.cropWidth}×${vt.cropHeight}` : ' · 전체 100%')
    if (statMotion) {
      if (mot?.kind === 'cut') statMotion.textContent = `장면 전환${cropTag}`
      else if (mot?.kind === 'motion') statMotion.textContent = `움직임${cropTag}`
      else if (mot?.kind === 'still') statMotion.textContent = `정지${cropTag}`
      else if (vt?.sceneCut) statMotion.textContent = `장면 전환${cropTag}`
      else if (vt?.visualMotion) statMotion.textContent = `화면 변화${cropTag}`
      else statMotion.textContent = vt ? `안정${cropTag}` : '스캔 중'
    }
  }
}

async function refreshDiagnostics() {
  if (!invoke || document.hidden) return
  try {
    state.diagnostics = await invoke('get_system_diagnostics')
    updateStatusUi()
  } catch {}
}

async function persistHistory() {
  try {
    await invoke('save_chat_history', { messages: state.messages.slice(-80) })
  } catch {}
}

async function ensureLocalModel() {
  if (state.connected) return true
  if (warmPromise) return warmPromise
  state.serverStarting = true
  state.connectionError = ''
  updateStatusUi()
  warmPromise = (async () => {
    try {
      await invoke('start_local_server')
      for (let i = 0; i < 150; i += 1) {
        try {
          const models = await invoke('check_connection')
          state.connected = true
          state.serverOwned = await invoke('server_status')
          state.connectionError = ''
          if (!state.settings.model && models.length) {
            state.settings.model = models[0]
          }
          toast(`로컬 모델 준비 완료 · ${displayModel()}`)
          void refreshDiagnostics()
          return true
        } catch {}
        await new Promise(r => setTimeout(r, 1000))
      }
      throw new Error('로컬 모델 서버(9931)가 시간 내에 응답하지 않았습니다.')
    } catch (err) {
      state.connectionError = String(err)
      toast(state.connectionError)
      return false
    } finally {
      state.serverStarting = false
      warmPromise = null
      updateStatusUi()
    }
  })()
  return warmPromise
}

// ---------------------------------------------------------------------------
// Live Sensing Loop (450ms fast Mutex poll: 5 FPS 768px frames + LiveAudioStatus + Relaxed Whisper Archive)
// ---------------------------------------------------------------------------
async function runSensingTick({ forceOs = false } = {}) {
  const share = state.share
  if (!share || share.tickBusy) return
  share.tickBusy = true
  share.tickCount += 1
  const pollOsAndAudio = forceOs || share.tickCount % 2 === 1
  const pollSpeech = share.audioActive && pollOsAndAudio
  try {
    const [visualTick, mediaSnap, audioStatus, transcriptSnap] = await Promise.all([
      invoke('v2_poll_visual_summary', {
        sincePreviewSeq: share.lastPreviewSeq,
        includePreview: state.monitorVisible,
      }).catch(() => null),
      pollOsAndAudio
        ? invoke('poll_os_media_state', { window: share.window, windowTitle: share.title }).catch(() => null)
        : Promise.resolve(null),
      pollOsAndAudio && share.audioActive
        ? invoke('live_audio_status', { token: share.token }).catch(() => null)
        : Promise.resolve(null),
      pollSpeech
        ? invoke('app_transcript', {
            token: share.token,
            at: Date.now(),
            flush: false,
            since: share.transcriptCursor,
          }).catch(() => null)
        : Promise.resolve(null),
    ])
    if (state.share !== share) return

    if (visualTick) {
      if (visualTick.title && visualTick.title !== share.title) {
        share.title = visualTick.title
      }
      state.lastVisualTick = visualTick
      if (Number.isFinite(visualTick.previewSeq)) {
        share.lastPreviewSeq = visualTick.previewSeq
      }

      if (visualTick.previewDataUrl) {
        const img = $('#live-preview-img')
        const ph = $('#preview-placeholder')
        if (img) {
          img.src = visualTick.previewDataUrl
          img.hidden = false
        }
        if (ph) ph.hidden = true
      }
    }

    const nowMs = Date.now()
    let mediaSwitched = false
    if (mediaSnap) {
      const syncRes = episode.syncMedia(mediaSnap, nowMs)
      if (syncRes.switched) {
        mediaSwitched = true
        // Barge-in #2: Media switch immediately stops TTS, aborts ANY in-flight generation, and clears KV media cache!
        stopSpeech()
        void invoke('v2_cancel_brain', { requestId: null }).catch(() => {})
        void invoke('v2_clear_media_cache').catch(() => {})
        if (mediaSnap.title) share.title = mediaSnap.title
        pushFeed('cut', `새 미디어 전환 → ${episode.current?.title || share.title}`)
      }
    }
    if (audioStatus) {
      episode.ingestAudioStatus(audioStatus, nowMs)
      if (share.audioActive && !share.audioUserMuted && !share.audioFallbackTried) {
        if (!audioStatus.active) {
          const errMsg = audioStatus.error ? ` (${String(audioStatus.error).slice(0, 48)})` : ''
          void switchShareAudioToSystem(share, `앱 소리 캡처 중단${errMsg} → PC 전체 소리(AIRI 제외)로 자동 전환`)
        } else if (share.audioScope === 'app') {
          const hasSignal = Boolean(audioStatus.lastSignalMs > 0 || (audioStatus.lastRms || 0) >= 45)
          if (hasSignal) {
            share.audioSilentMotionSinceMs = 0
          } else {
            const visiblyPlaying = Boolean(
              visualTick?.visualMotion ||
              visualTick?.sceneCut ||
              episode.current?.playbackStatus === 'playing'
            )
            if (visiblyPlaying) {
              if (!share.audioSilentMotionSinceMs) share.audioSilentMotionSinceMs = nowMs
              if (nowMs - share.audioSilentMotionSinceMs >= 6_000) {
                void switchShareAudioToSystem(share, '앱 PID 소리 미감지(6초) → PC 전체 소리(AIRI 제외)로 자동 전환')
              }
            }
          }
        }
      }
    }
    if (transcriptSnap) {
      if (Number.isFinite(transcriptSnap.cursor) && transcriptSnap.cursor > share.transcriptCursor) {
        share.transcriptCursor = transcriptSnap.cursor
      }
      if (!mediaSwitched && transcriptSnap.completed?.length) {
        const added = episode.ingestSpeechLines(transcriptSnap.completed, nowMs)
        if (added > 0) {
          for (const line of transcriptSnap.completed) {
            const tag = Array.isArray(line.prosody) && line.prosody.length ? ` (${line.prosody[0]})` : ''
            pushFeed('speech', `${line.text}${tag}`)
          }
        }
      }
    }
    if (visualTick) {
      const vRes = episode.ingestVisualTick(visualTick)
      if (vRes.sceneCut) pushFeed('cut', `장면 전환 (타일 ${visualTick.tileMaxScore})`)
    }

    updateStatusUi()

    const userTyping = Boolean(($('#draft')?.value || '').trim())
    const isIdle = state.connected && !state.busy && !state.proactiveBusy && !state.speaking && !userTyping

    if (isIdle && state.settings.proactiveEnabled) {
      const proGate = episode.evaluateProactiveTrigger(nowMs)
      if (proGate.allow) {
        void runProactiveCheck()
      }
    }
  } finally {
    share.tickBusy = false
  }
}

async function runProactiveCheck() {
  if (!state.share || state.busy || state.proactiveBusy || !state.connected) return
  const req = episode.prepareProactiveTurn(Date.now())
  if (!req) return
  state.proactiveBusy = true
  const reqId = crypto.randomUUID()
  const startedAt = performance.now()
  try {
    const reply = await invoke('v2_proactive_check', {
      requestId: reqId,
      messages: req.messages,
      dynamicSystemSuffix: req.dynamicSystemSuffix || null,
      attachFrame: req.attachFrame,
      sinceFrameMs: req.sinceFrameMs,
      audioToken: state.share?.audioActive ? state.share.token : null,
      attachAudio: req.attachAudio,
      sinceAudioMs: req.sinceAudioMs,
      mediaTurnId: reqId,
    })
    if (!reply || reply.action !== 'speak' || !reply.message) {
      if (reply?.sceneNote) {
        episode.ingestSceneNote(reply.sceneNote, Date.now())
      }
      episode.markProactiveSilent({
        newestFrameMs: reply?.newestFrameMs || 0,
        newestAudioMs: reply?.newestAudioMs || 0,
        nowMs: Date.now(),
      })
      return
    }
    if (reply.sceneNote) {
      episode.ingestSceneNote(reply.sceneNote, Date.now())
    }
    if (state.busy || ($('#draft')?.value || '').trim()) return
    if (episode.isDuplicateDraft(reply.message)) {
      episode.markProactiveSilent({
        newestFrameMs: reply.newestFrameMs || 0,
        newestAudioMs: reply.newestAudioMs || 0,
        nowMs: Date.now(),
      })
      return
    }

    episode.commitTurn('', reply.message, {
      isProactive: true,
      newestFrameMs: reply.newestFrameMs || 0,
      newestAudioMs: reply.newestAudioMs || 0,
      mediaId: reply.mediaId || null,
      nowMs: Date.now(),
    })
    state.messages.push({ role: 'assistant', content: reply.message })
    const ms = Math.round(performance.now() - startedAt)
    const tags = []
    if (reply.attachedCount > 0) tags.push(`${state.manualCropActive ? '고정영역' : '화면'} ${reply.attachedCount}컷`)
    if (reply.attachedAudio) tags.push(`원음 ${(reply.audioDurationMs / 1000).toFixed(1)}초`)
    if (Number.isFinite(reply.promptCachedTokens) && reply.promptCachedTokens > 0) {
      tags.push(`KV ${reply.promptCachedTokens}`)
    }
    addMessageNode('assistant', reply.message, {
      meta: `먼저 말하기 · ${ms}ms${tags.length ? ' · ' + tags.join(' + ') : ''}`,
    })
    speakText(reply.message)
    void persistHistory()
  } catch (err) {
    const msg = String(err || '')
    if (msg && !msg.includes('__ABORTED__')) {
      pushFeed('cut', `먼저 말하기 지연: ${msg.slice(0, 72)}`)
    }
  } finally {
    state.proactiveBusy = false
  }
}

async function switchShareAudioToSystem(share, reason) {
  if (!share || state.share !== share || share.audioUserMuted || share.audioFallbackTried) return
  share.audioFallbackTried = true
  try {
    await invoke('stop_app_audio', { token: share.token }).catch(() => {})
    await invoke('start_app_audio', {
      token: share.token,
      window: 0,
      pid: 0,
      scope: 'system',
      language: 'ko',
      enableWhisper: true,
    })
    if (state.share !== share) {
      await invoke('stop_app_audio', { token: share.token }).catch(() => {})
      return
    }
    share.audioActive = true
    share.audioScope = 'system'
    share.transcriptCursor = 0
    share.audioSilentMotionSinceMs = 0
    pushFeed('speech', reason)
    updateStatusUi()
    toast('PC 전체 소리(AIRI 제외)로 자동 전환했습니다.')
  } catch (err) {
    share.audioActive = false
    share.audioScope = 'none'
    updateStatusUi()
    toast('PC 소리 자동 전환 실패: ' + String(err).slice(0, 72))
  }
}

async function startWindowShare(source) {
  await stopWindowShare()
  await invoke('v2_reset_visual_sensing').catch(() => {})
  state.feedItems = []
  renderFeed()
  const token = crypto.randomUUID()
  let audioActive = false
  let audioScope = 'none'
  let audioFallbackTried = false
  try {
    await invoke('start_app_audio', {
      token,
      window: source.window,
      pid: source.pid,
      scope: 'app',
      language: 'ko',
      enableWhisper: true,
    })
    audioActive = true
    audioScope = 'app'
  } catch (err) {
    // Immediate fallback to system loopback (excluding AIRI itself) when app-PID capture fails
    audioFallbackTried = true
    try {
      await invoke('start_app_audio', {
        token,
        window: 0,
        pid: 0,
        scope: 'system',
        language: 'ko',
        enableWhisper: true,
      })
      audioActive = true
      audioScope = 'system'
      pushFeed('speech', '앱 PID 오디오 미지원 → PC 전체 소리(AIRI 제외)로 연결')
    } catch (sysErr) {
      toast('오디오 캡처 실패(화면만 공유): ' + String(sysErr || err).slice(0, 80))
    }
  }
  await invoke('v2_start_visual_stream', {
    window: source.window,
    pid: source.pid,
  }).catch(err => toast('5 FPS 시각 스레드 시작 실패: ' + String(err).slice(0, 80)))

  episode.syncMedia({ title: source.title, playbackStatus: 'playing' }, Date.now())
  state.share = {
    token,
    window: source.window,
    pid: source.pid,
    title: source.title,
    audioActive,
    audioScope,
    audioUserMuted: false,
    audioFallbackTried,
    audioSilentMotionSinceMs: 0,
    tickBusy: false,
    tickCount: 0,
    lastPreviewSeq: 0,
    transcriptCursor: 0,
    timer: setInterval(() => { void runSensingTick() }, 450),
  }
  state.manualCropActive = false
  state.selectingCrop = false
  state.cropDrag = null
  pushFeed('cut', `전체 창 100%(1280px 2컷) + 네이티브 원음 공유 시작 · ${source.title}`)
  updateStatusUi()
  setTimeout(() => { void runSensingTick({ forceOs: true }) }, 260)
  if (!state.connected) void ensureLocalModel()
  toast(`공유 시작 · ${source.title.slice(0, 38)}`)
}

async function stopWindowShare() {
  const share = state.share
  if (!share) return
  clearInterval(share.timer)
  state.share = null
  state.lastVisualTick = null
  state.manualCropActive = false
  state.selectingCrop = false
  state.cropDrag = null
  episode.endShare()
  stopSpeech()
  await invoke('v2_cancel_brain', { requestId: null }).catch(() => {})
  await invoke('v2_clear_media_cache').catch(() => {})
  await invoke('v2_stop_visual_stream').catch(() => {})
  await invoke('stop_app_audio', { token: share.token }).catch(() => {})
  await invoke('v2_reset_visual_sensing').catch(() => {})
  updateStatusUi()
}

async function submitChat() {
  const input = $('#draft')
  const text = (input?.value || '').trim()
  if (!text) return
  if (!state.connected) {
    toast('로컬 모델 서버가 아직 준비 중입니다.')
    void ensureLocalModel()
    return
  }

  stopSpeech()
  // Barge-in #1: If AI is still streaming a previous reply (or proactive check), abort it IMMEDIATELY and take the new question!
  if (state.busy && state.requestId) {
    await invoke('v2_cancel_brain', { requestId: state.requestId }).catch(() => {})
  } else {
    void invoke('v2_abort_background').catch(() => {})
  }

  input.value = ''
  const extraImage = state.attachment?.image || null
  state.attachment = null
  if ($('#attachment-label')) $('#attachment-label').textContent = ''

  if (state.share && !state.share.tickBusy) {
    await runSensingTick({ forceOs: true })
  }

  const reqId = crypto.randomUUID()
  state.busy = true
  state.requestId = reqId
  state.lastFinishedMeta = null
  episode.beginAnswerTurn()

  state.messages.push({ role: 'user', content: text })
  addMessageNode('user', text)
  const { bubble, body } = addMessageNode('assistant', '', { streaming: true })

  const turn = state.share
    ? episode.prepareUserTurn(text, Date.now())
      : {
          messages: state.messages.slice(state.toneFloorIndex).slice(-10).map(m => ({ role: m.role, content: m.content })),
          dynamicSystemSuffix: '',
          cleanUserUtterance: text,
          attachFrame: false,
          attachPair: false,
          hdDetail: false,
          attachAudio: false,
          sinceFrameMs: 0,
          sinceAudioMs: 0,
          usedArchive: false,
        }

  const startedAt = performance.now()
  try {
    const reply = await invoke('v2_chat_stream', {
      requestId: reqId,
      messages: turn.messages,
      dynamicSystemSuffix: turn.dynamicSystemSuffix || null,
      attachFrame: turn.attachFrame,
      sinceFrameMs: turn.sinceFrameMs,
      attachPair: turn.attachPair,
      hdDetail: turn.hdDetail,
      extraImageUrl: extraImage,
      audioToken: state.share?.audioActive ? state.share.token : null,
      attachAudio: turn.attachAudio,
      sinceAudioMs: turn.sinceAudioMs,
      mediaTurnId: reqId,
    })
    if (state.requestId !== reqId) return
    const finalText = String(reply || bubble.textContent || '').trim() || '응답을 받지 못했습니다.'
    bubble.textContent = finalText
    const ms = Math.round(performance.now() - startedAt)
    const fin = state.lastFinishedMeta
    const visParts = []
    if (extraImage) {
      visParts.push('첨부 이미지')
    } else if (fin?.attachedCount > 0) {
      const label = turn.hdDetail ? 'HD' : (state.manualCropActive ? '고정영역' : '화면')
      visParts.push(`${label} ${fin.attachedCount}컷`)
    }
    if (fin?.attachedAudio) {
      visParts.push(`원음 ${(fin.audioDurationMs / 1000).toFixed(1)}초`)
    }
    if (Number.isFinite(fin?.promptCachedTokens) && fin.promptCachedTokens > 0) {
      visParts.push(`KV ${fin.promptCachedTokens}`)
    }
    if (turn.usedSpeechContext) {
      visParts.push('음성인식')
    }
    if (turn.usedArchive) {
      visParts.push('과거기억')
    }
    const visLabel = visParts.length ? ` · ${visParts.join(' + ')}` : ' · 텍스트 대화'
    const meta = document.createElement('span')
    meta.className = 'msg-meta'
    meta.textContent = `${displayModel()} · ${ms}ms${visLabel}`
    body.append(meta)

    if (state.share) {
      if (fin?.sceneNote) {
        episode.ingestSceneNote(fin.sceneNote, Date.now())
      }
      episode.commitTurn(turn.cleanUserUtterance, finalText, {
        isProactive: false,
        newestFrameMs: fin?.newestFrameMs || 0,
        newestAudioMs: fin?.newestAudioMs || 0,
        mediaId: fin?.mediaId || null,
        nowMs: Date.now(),
      })
    }
    state.messages.push({ role: 'assistant', content: finalText })
    speakText(finalText)
    void persistHistory()
  } catch (err) {
    const msg = String(err)
    if (msg.includes('__ABORTED__') || state.requestId !== reqId) {
      const partial = String(bubble.textContent || '').trim()
      if (partial) {
        bubble.textContent = partial
        if (state.share) {
          episode.commitTurn(turn.cleanUserUtterance, partial, {
            isProactive: false,
            nowMs: Date.now(),
          })
        }
        state.messages.push({ role: 'assistant', content: partial })
      } else {
        bubble.textContent = '(새 메시지로 전환됨)'
        bubble.style.color = '#647167'
      }
      return
    }
    bubble.textContent = `오류: ${msg}`
    bubble.style.color = '#b54036'
  } finally {
    if (state.requestId === reqId) {
      episode.endAnswerTurn()
      state.busy = false
      state.requestId = null
      state.pendingBubble = null
      updateStatusUi()
    }
  }
}

// ---------------------------------------------------------------------------
// Modals: Share Window Picker & 1-Click Pluggable Model Switcher
// ---------------------------------------------------------------------------
async function openShareModal() {
  lastFocus = document.activeElement
  const sources = await invoke('audio_sources').catch(() => [])
  const rows = sources.length
    ? sources.map(s =>
        `<label class="source-row"><input type="radio" name="share-win" value="${s.window}:${s.pid}" data-window="${s.window}" data-pid="${s.pid}" data-title="${escapeHtml(s.title)}"><span>${escapeHtml(s.title)}</span></label>`
      ).join('')
    : '<p class="hint">공유 가능한 열린 창을 찾지 못했습니다. 원하는 창을 띄운 뒤 새로고침하세요.</p>'
  $('#overlay').innerHTML =
    '<div class="backdrop"><section class="modal-card" role="dialog" aria-label="화면 공유">' +
    '<header class="modal-head"><strong>함께 볼 창 선택</strong><button class="close-btn" data-action="close">×</button></header>' +
    `<div class="modal-body"><p class="hint">기본은 전체 창 100%(1280px 2컷)과 앱 원음(Gemma 4 E4B 직결) + 15초+ Whisper를 연결하며, 필요 시 '영역 지정'으로 원하는 부분만 1회 고정할 수 있습니다.</p>${rows}</div>` +
    '<div class="modal-actions"><button class="btn" data-action="refresh-share">새로고침</button><button class="btn primary" data-action="confirm-share">공유 시작</button></div>' +
    '</section></div>'
}

async function openSettingsModal() {
  lastFocus = document.activeElement
  state.presets = await invoke('discover_local_models').catch(() => [])
  const s = state.settings
  const presetCards = state.presets.map(p => {
    const selected = p.modelPath === s.model
    const tags = [
      `<span class="tag">VRAM ~${(p.vramMib / 1024).toFixed(1)}GB</span>`,
      p.supportsVision ? '<span class="tag">비전</span>' : '',
      p.kvCacheVerified ? '<span class="tag">KV캐시 검증</span>' : '<span class="tag warn">KV 미지원</span>',
    ].filter(Boolean).join('')
    return (
      `<button type="button" class="preset-card${selected ? ' selected' : ''}" data-preset-id="${escapeHtml(p.id)}">` +
      `<div class="preset-top"><strong>${escapeHtml(p.label)}</strong><div class="preset-tags">${tags}</div></div>` +
      `<span class="hint">${escapeHtml(p.note)}</span>` +
      '</button>'
    )
  }).join('')

  $('#overlay').innerHTML =
    '<div class="backdrop"><section class="modal-card" role="dialog" aria-label="모델 및 설정">' +
    '<header class="modal-head"><strong>로컬 모델 교체 · 설정</strong><button class="close-btn" data-action="close">×</button></header>' +
    '<div class="modal-body">' +
    '<div class="field"><span>검증된 로컬 모델 프리셋 (클릭 시 자동 입력 · 저장하면 즉시 서버 전환)</span>' +
    `<div class="preset-list">${presetCards || '<p class="hint">자동 탐색된 모델이 없습니다.</p>'}</div></div>` +
    `<label class="field">모델 ID 또는 로컬 GGUF 경로<input id="set-model" value="${escapeHtml(s.model)}" spellcheck="false"></label>` +
    `<label class="field">mmproj GGUF 경로 (비워두면 HF 자동 포함 또는 자동 탐색)<input id="set-mmproj" value="${escapeHtml(s.mmprojPath || '')}" spellcheck="false"></label>` +
    `<label class="field">LoRA 경로 (선택)<input id="set-lora" value="${escapeHtml(s.loraPath || '')}" spellcheck="false"></label>` +
    `<label class="field">로컬 llama-server 주소<input id="set-url" value="${escapeHtml(s.baseUrl)}" spellcheck="false"></label>` +
    `<label class="field">llama-server.exe 경로<input id="set-exe" value="${escapeHtml(s.serverExecutable)}" spellcheck="false"></label>` +
    `<label class="field">말투<select id="set-tone"><option value="casual"${s.companionTone !== 'polite' ? ' selected' : ''}>편한 반말 친구체</option><option value="polite"${s.companionTone === 'polite' ? ' selected' : ''}>담백한 해요체</option></select></label>` +
    `<label class="checkline"><input type="checkbox" id="set-proactive"${s.proactiveEnabled ? ' checked' : ''}>능동 먼저 말하기 켜기 ([SILENT] 기본값)</label>` +
    `<label class="checkline"><input type="checkbox" id="set-voice"${s.voiceEnabled ? ' checked' : ''}>로컬 한국어 TTS 음성 출력 켜기</label>` +
    `<label class="field">고정 사용자 메모 (최대 5줄)<textarea id="set-profile" rows="3">${escapeHtml((s.userProfile || []).join('\n'))}</textarea></label>` +
    '</div>' +
    '<div class="modal-actions">' +
    '<button class="btn danger" data-action="clear-chat">대화 초기화</button>' +
    '<button class="btn" data-action="restart-server">서버 재시작</button>' +
    '<button class="btn primary" data-action="save-settings">저장 및 적용</button>' +
    '</div></section></div>'
}

function closeOverlay() {
  $('#overlay').innerHTML = ''
  if (lastFocus?.isConnected) lastFocus.focus()
}

// ---------------------------------------------------------------------------
// Event Handlers & Startup
// ---------------------------------------------------------------------------
document.addEventListener('click', async e => {
  const presetBtn = e.target.closest('[data-preset-id]')
  if (presetBtn) {
    const p = state.presets.find(x => x.id === presetBtn.dataset.presetId)
    if (p) {
      if ($('#set-model')) $('#set-model').value = p.modelPath
      if ($('#set-mmproj')) $('#set-mmproj').value = p.mmprojPath || ''
      if ($('#set-lora')) $('#set-lora').value = p.loraPath || ''
      document.querySelectorAll('.preset-card').forEach(c => c.classList.toggle('selected', c === presetBtn))
      toast(`프리셋 선택: ${p.label} — '저장 및 적용'을 누르면 전환됩니다.`)
    }
    return
  }

  const btn = e.target.closest('button')
  if (!btn) return

  if (btn.id === 'settings-button') { void openSettingsModal(); return }
  if (btn.id === 'connect-button') { void ensureLocalModel(); return }
  if (btn.id === 'quick-share' || btn.dataset.action === 'open-share') { void openShareModal(); return }
  if (btn.id === 'toggle-monitor-btn') {
    state.monitorVisible = !state.monitorVisible
    $('#workspace')?.classList.toggle('monitor-hidden', !state.monitorVisible)
    btn.setAttribute('aria-expanded', String(state.monitorVisible))
    return
  }
  if (btn.id === 'pin-top-btn') {
    const nextPin = !state.settings.alwaysOnTop
    state.settings.alwaysOnTop = nextPin
    await window.__TAURI__?.window?.getCurrentWindow()?.setAlwaysOnTop(nextPin).catch(() => {})
    await invoke('save_settings', { settings: state.settings }).catch(() => {})
    updateStatusUi()
    toast(nextPin ? '창을 항상 위에 고정했습니다.' : '항상 위 고정을 해제했습니다.')
    return
  }
  if (btn.id === 'voice-toggle-button') {
    state.settings.voiceEnabled = !state.settings.voiceEnabled
    if (!state.settings.voiceEnabled) stopSpeech()
    await invoke('save_settings', { settings: state.settings }).catch(() => {})
    updateStatusUi()
    return
  }
  if (btn.id === 'proactive-toggle-button') {
    state.settings.proactiveEnabled = !state.settings.proactiveEnabled
    await invoke('save_settings', { settings: state.settings }).catch(() => {})
    updateStatusUi()
    return
  }
  if (btn.id === 'attach') { $('#file').click(); return }

  const action = btn.dataset.action
  if (action === 'close') { closeOverlay(); return }
  if (action === 'refresh-share') { await openShareModal(); return }
  if (action === 'confirm-share') {
    const picked = document.querySelector('input[name="share-win"]:checked')
    if (!picked) { toast('공유할 창을 선택해 주세요.'); return }
    const source = {
      window: Number(picked.dataset.window),
      pid: Number(picked.dataset.pid),
      title: picked.dataset.title || '',
    }
    closeOverlay()
    await startWindowShare(source)
    return
  }
  if (action === 'stop-share') {
    await stopWindowShare()
    toast('화면 공유를 중지했습니다.')
    return
  }
  if (action === 'toggle-manual-crop' && state.share) {
    if (state.selectingCrop) {
      state.selectingCrop = false
      state.cropDrag = null
      if ($('#crop-rect')) $('#crop-rect').hidden = true
      updateStatusUi()
      return
    }
    if (state.manualCropActive) {
      await invoke('v2_set_manual_crop', { x0: null, y0: null, x1: null, y1: null }).catch(() => {})
      state.manualCropActive = false
      pushFeed('cut', '수동 영역 해제 → 전체 창 100%(1280px) 복귀')
      toast('전체 창 100%로 복귀했습니다.')
      void runSensingTick({ forceOs: false })
      updateStatusUi()
      return
    }
    state.selectingCrop = true
    state.cropDrag = null
    if ($('#crop-rect')) $('#crop-rect').hidden = true
    updateStatusUi()
    toast('미리보기 위에서 고정할 영상 영역을 드래그하세요.')
    return
  }
  if (action === 'toggle-share-audio' && state.share) {
    if (state.share.audioActive) {
      await invoke('stop_app_audio', { token: state.share.token }).catch(() => {})
      state.share.audioActive = false
      state.share.audioScope = 'none'
      state.share.audioUserMuted = true
    } else {
      state.share.audioUserMuted = false
      state.share.audioFallbackTried = false
      state.share.audioSilentMotionSinceMs = 0
      state.share.transcriptCursor = 0
      try {
        await invoke('start_app_audio', {
          token: state.share.token,
          window: state.share.window,
          pid: state.share.pid,
          scope: 'app',
          language: 'ko',
          enableWhisper: true,
        })
        state.share.audioActive = true
        state.share.audioScope = 'app'
      } catch (err) {
        await switchShareAudioToSystem(state.share, '앱 소리 재연결 실패 → PC 전체 소리(AIRI 제외)로 전환')
        if (!state.share.audioActive) toast(String(err))
      }
    }
    updateStatusUi()
    return
  }
  if (action === 'clear-chat') {
    state.messages = []
    state.toneFloorIndex = 0
    episode.resetAll()
    void invoke('v2_clear_media_cache').catch(() => {})
    renderAllMessages()
    await persistHistory()
    closeOverlay()
    toast('대화 기록을 초기화했습니다.')
    return
  }
  if (action === 'restart-server') {
    await invoke('stop_local_server').catch(() => {})
    state.connected = false
    closeOverlay()
    void ensureLocalModel()
    return
  }
  if (action === 'save-settings') {
    const next = {
      ...state.settings,
      model: $('#set-model').value.trim(),
      mmprojPath: $('#set-mmproj').value.trim(),
      loraPath: $('#set-lora').value.trim(),
      baseUrl: $('#set-url').value.trim().replace(/\/$/, ''),
      serverExecutable: $('#set-exe').value.trim(),
      companionTone: $('#set-tone').value,
      proactiveEnabled: $('#set-proactive').checked,
      voiceEnabled: $('#set-voice').checked,
      userProfile: ($('#set-profile').value || '').split(/\r?\n/).map(s => s.trim()).filter(Boolean).slice(0, 5),
    }
    try {
      const serverChanged =
        next.model !== state.settings.model ||
        next.mmprojPath !== state.settings.mmprojPath ||
        next.loraPath !== state.settings.loraPath ||
        next.baseUrl !== state.settings.baseUrl ||
        next.serverExecutable !== state.settings.serverExecutable
      const toneChanged = next.companionTone !== state.settings.companionTone
      state.settings = await invoke('save_settings', { settings: next })
      if (toneChanged) {
        // Clear old tone momentum from dialogue history so casual <-> polite switches cleanly on the very next turn!
        episode.resetDialogueHistory()
        state.toneFloorIndex = state.messages.length
        void invoke('v2_clear_media_cache').catch(() => {})
      }
      closeOverlay()
      updateStatusUi()
      toast(serverChanged ? `모델 전환 중: ${displayModel(next.model)}` : '설정을 저장했습니다.')
      if (serverChanged) {
        await invoke('stop_local_server').catch(() => {})
        state.connected = false
        void ensureLocalModel()
      }
    } catch (err) {
      toast(String(err))
    }
  }
})

document.addEventListener('submit', e => {
  if (e.target.id === 'chat-form') {
    e.preventDefault()
    void submitChat()
  }
})

document.addEventListener('input', e => {
  if (e.target.id === 'draft' && e.target.value.trim()) {
    stopSpeech()
    if (state.proactiveBusy) {
      void invoke('v2_abort_background').catch(() => {})
    }
  }
})

document.addEventListener('change', e => {
  if (e.target.id === 'file' && e.target.files?.[0]) {
    const file = e.target.files[0]
    const reader = new FileReader()
    reader.onload = () => {
      state.attachment = { name: file.name, image: String(reader.result || '') }
      if ($('#attachment-label')) $('#attachment-label').textContent = `첨부됨 · ${file.name}`
    }
    reader.readAsDataURL(file)
  }
})

document.addEventListener('keydown', e => {
  if (e.key === 'Escape') {
    if (state.selectingCrop) {
      state.selectingCrop = false
      state.cropDrag = null
      if ($('#crop-rect')) $('#crop-rect').hidden = true
      updateStatusUi()
      return
    }
    stopSpeech()
    if (state.busy && state.requestId) {
      void invoke('v2_cancel_brain', { requestId: state.requestId }).catch(() => {})
    }
    closeOverlay()
  }
  if (e.target.id === 'draft' && e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
    e.preventDefault()
    void submitChat()
  }
})

function getRenderedPreviewBounds() {
  const img = $('#live-preview-img')
  const overlay = $('#crop-overlay')
  if (!img || !overlay || !img.naturalWidth || !img.naturalHeight) return null
  const ovRect = overlay.getBoundingClientRect()
  const scale = Math.min(ovRect.width / img.naturalWidth, ovRect.height / img.naturalHeight)
  const rw = img.naturalWidth * scale
  const rh = img.naturalHeight * scale
  const rx = (ovRect.width - rw) / 2
  const ry = (ovRect.height - rh) / 2
  return { ovRect, rx, ry, rw, rh }
}

document.addEventListener('pointerdown', e => {
  if (!state.selectingCrop) return
  const overlay = $('#crop-overlay')
  if (!overlay || !e.target.closest('#crop-overlay')) return
  const b = getRenderedPreviewBounds()
  if (!b) return
  e.preventDefault()
  const x = Math.max(b.rx, Math.min(b.rx + b.rw, e.clientX - b.ovRect.left))
  const y = Math.max(b.ry, Math.min(b.ry + b.rh, e.clientY - b.ovRect.top))
  state.cropDrag = { x0: x, y0: y, x1: x, y1: y, bounds: b }
  const rectEl = $('#crop-rect')
  if (rectEl) {
    rectEl.hidden = false
    rectEl.style.left = `${x}px`
    rectEl.style.top = `${y}px`
    rectEl.style.width = '0px'
    rectEl.style.height = '0px'
  }
})

document.addEventListener('pointermove', e => {
  if (!state.selectingCrop || !state.cropDrag) return
  const { bounds: b } = state.cropDrag
  const x = Math.max(b.rx, Math.min(b.rx + b.rw, e.clientX - b.ovRect.left))
  const y = Math.max(b.ry, Math.min(b.ry + b.rh, e.clientY - b.ovRect.top))
  state.cropDrag.x1 = x
  state.cropDrag.y1 = y
  const rectEl = $('#crop-rect')
  if (rectEl) {
    rectEl.style.left = `${Math.min(state.cropDrag.x0, x)}px`
    rectEl.style.top = `${Math.min(state.cropDrag.y0, y)}px`
    rectEl.style.width = `${Math.abs(x - state.cropDrag.x0)}px`
    rectEl.style.height = `${Math.abs(y - state.cropDrag.y0)}px`
  }
})

document.addEventListener('pointerup', async () => {
  if (!state.selectingCrop || !state.cropDrag) return
  const { x0, y0, x1, y1, bounds: b } = state.cropDrag
  state.cropDrag = null
  state.selectingCrop = false
  if ($('#crop-rect')) $('#crop-rect').hidden = true

  const nx0 = (Math.min(x0, x1) - b.rx) / b.rw
  const ny0 = (Math.min(y0, y1) - b.ry) / b.rh
  const nx1 = (Math.max(x0, x1) - b.rx) / b.rw
  const ny1 = (Math.max(y0, y1) - b.ry) / b.rh

  if (nx1 - nx0 < 0.08 || ny1 - ny0 < 0.08) {
    toast('영역이 너무 작습니다. 영상 전체를 덮도록 넓게 드래그해 주세요.')
    updateStatusUi()
    return
  }
  try {
    const res = await invoke('v2_set_manual_crop', { x0: nx0, y0: ny0, x1: nx1, y1: ny1 })
    const [active, dw, dh] = Array.isArray(res) ? res : [true, 0, 0]
    state.manualCropActive = Boolean(active)
    const dimLabel = dw && dh ? `${dw}×${dh}` : '고정됨'
    pushFeed('cut', `수동 영상 영역 고정 (${dimLabel})`)
    toast(`영상 영역을 고정했습니다 (${dimLabel}). '전체 복귀'로 언제든 해제할 수 있습니다.`)
    void runSensingTick({ forceOs: false })
  } catch (err) {
    toast(String(err))
  }
  updateStatusUi()
})

async function init() {
  if (!invoke || !listen) return
  await profilePhoto.load().catch(() => {})
  state.settings = await invoke('get_settings')
  state.messages = await invoke('load_chat_history').catch(() => [])
  renderAllMessages()
  renderFeed()

  await listen('chat-delta', ({ payload }) => {
    if (payload.requestId !== state.requestId || !state.pendingBubble) return
    state.pendingBubble.textContent += payload.content
    $('#messages').scrollTop = $('#messages').scrollHeight
  })
  await listen('chat-finished', ({ payload }) => {
    if (payload.requestId === state.requestId) {
      state.lastFinishedMeta = payload
    }
  })

  updateStatusUi()
  void refreshDiagnostics()
  diagTimer = setInterval(() => { void refreshDiagnostics() }, 30000)
  void ensureLocalModel()
}

window.addEventListener('beforeunload', () => {
  if (diagTimer) clearInterval(diagTimer)
})

init().catch(err => toast(String(err)))
