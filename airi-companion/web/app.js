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
  share: null, // { token, window, pid, title, audioActive, timer, tickBusy, tickCount, lastOcrSeq }
  proactiveBusy: false,
  monitorVisible: true,
  previewMode: 'live', // 'live' | 'storyboard'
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

function stopSpeech() {
  if ('speechSynthesis' in window) window.speechSynthesis.cancel()
  state.speaking = false
}

function speakText(text) {
  if (!state.settings.voiceEnabled || !('speechSynthesis' in window)) return
  const clean = String(text || '').replace(/[*_`#[\]()]/g, '').trim()
  if (!clean) return
  window.speechSynthesis.cancel()
  const u = new SpeechSynthesisUtterance(clean)
  u.lang = 'ko-KR'
  u.rate = 1.06
  u.onstart = () => { state.speaking = true }
  u.onend = () => { state.speaking = false }
  u.onerror = () => { state.speaking = false }
  window.speechSynthesis.speak(u)
}

function pushFeed(kind, text) {
  const clean = String(text || '').trim()
  if (!clean) return
  const clock = formatClock(episode.current?.positionMs || 0)
  state.feedItems.push({ kind, clock, text: clean.slice(0, 140) })
  if (state.feedItems.length > 40) state.feedItems.shift()
  renderFeed()
}

function renderFeed() {
  const box = $('#sensing-feed')
  if (!box) return
  if (!state.feedItems.length) {
    box.innerHTML = '<div class="feed-empty">화면 공유를 시작하면 실시간 인식 로그가 여기에 흐릅니다.</div>'
    return
  }
  const tagLabel = { caption: '자막', speech: '음성', ocr: 'OCR', cut: '화면' }
  box.innerHTML = state.feedItems.slice(-28).map(item =>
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
      '<p>왼쪽에서 유튜브·쇼츠·강의 창을 공유하면 <strong>SMTC 재생시각 + 자막 + OCR + Whisper+DSP + 멀티프레임 비전</strong>으로 함께 보며 대화합니다.<br>상단 <strong>모델 · 설정</strong>에서 Gemma 4 E4B / DuduAIRI v5 / E2B / Mage-VL 등을 1클릭으로 전환할 수 있습니다.</p>' +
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
    if (audioBtn) audioBtn.textContent = state.share?.audioActive ? '소리 ON' : '소리 OFF'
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
    if (statKf) statKf.textContent = '0장'
    if (statMotion) statMotion.textContent = '대기'
    if ($('#live-preview-img')) $('#live-preview-img').hidden = true
    if ($('#preview-placeholder')) $('#preview-placeholder').hidden = false
  } else {
    if (fmtBadge) fmtBadge.textContent = formatLabel(ep?.contentFormat)
    if (titleEl) titleEl.textContent = ep?.title || state.share.title || ''
    const playGlyph = ep?.playbackStatus === 'paused' ? '⏸ 일시정지' : '▶ 재생 중'
    const clock = ep?.durationMs > 0
      ? `${formatClock(ep.positionMs)} / ${formatClock(ep.durationMs)}`
      : formatClock(ep?.positionMs || 0)
    if (statPlay) statPlay.textContent = `${playGlyph} · ${clock}`
    const srcs = []
    if (ep?.captionAvailable) srcs.push('유튜브 자막')
    if (state.share.audioActive) srcs.push('Whisper+DSP')
    srcs.push('WinRT OCR')
    if (statSrc) statSrc.textContent = srcs.join(' + ')
    const vt = state.lastVisualTick
    const roiTag = vt?.activeRoi?.locked
      ? `ROI ${Math.round((vt.activeRoi.x1 - vt.activeRoi.x0) * 100)}×${Math.round((vt.activeRoi.y1 - vt.activeRoi.y0) * 100)}%`
      : '전체 창'
    if (statKf) statKf.textContent = `${vt?.ringFrameCount ?? 0}프레임 · ${roiTag}`
    if (statMotion) {
      if (vt?.visualSwipe) statMotion.textContent = `스와이프 전환 (L1 ${vt.changeScore})`
      else if (vt?.sceneCut) statMotion.textContent = `장면 전환 (L1 ${vt.changeScore})`
      else if (vt?.visualMotion) statMotion.textContent = `동작 감지 (L1 ${vt.changeScore})`
      else statMotion.textContent = vt ? `안정 (L1 ${vt.changeScore})` : '스캔 중'
    }
    const pmBtn = $('#preview-mode-btn')
    if (pmBtn) {
      pmBtn.textContent = state.previewMode === 'storyboard' ? '실시간 ROI 보기' : 'AI 스토리보드 보기'
      pmBtn.classList.toggle('pinned', state.previewMode === 'storyboard')
    }
  }
}

async function refreshDiagnostics() {
  if (!invoke) return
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
// Live Sensing Loop (450ms fast Mutex poll over 5 FPS Rust ring buffer + 900ms OS/Audio poll)
// ---------------------------------------------------------------------------
async function runSensingTick({ forceOs = false } = {}) {
  const share = state.share
  if (!share || share.tickBusy) return
  share.tickBusy = true
  share.tickCount += 1
  const pollOsAndAudio = forceOs || share.tickCount % 2 === 1
  try {
    const wantLivePreview = state.monitorVisible && state.previewMode === 'live'
    const wantStoryboard = state.monitorVisible && state.previewMode === 'storyboard'
    const [visualTick, mediaSnap, transcriptSnap] = await Promise.all([
      invoke('v2_poll_visual_summary', {
        sinceOcrSeq: share.lastOcrSeq || 0,
        includePreview: wantLivePreview,
        includeStoryboard: wantStoryboard,
      }).catch(() => null),
      pollOsAndAudio
        ? invoke('poll_os_media_state', { window: share.window, windowTitle: share.title }).catch(() => null)
        : Promise.resolve(null),
      pollOsAndAudio && share.audioActive
        ? invoke('app_transcript', { token: share.token, at: Date.now(), flush: false }).catch(() => null)
        : Promise.resolve(null),
    ])
    if (state.share !== share) return

    if (visualTick) {
      if (visualTick.title && visualTick.title !== share.title) {
        share.title = visualTick.title
      }
      if (Number.isFinite(visualTick.lastOcrSeq)) {
        share.lastOcrSeq = visualTick.lastOcrSeq
      }
      state.lastVisualTick = visualTick

      const imgSrc = state.previewMode === 'storyboard'
        ? (visualTick.storyboardDataUrl || visualTick.previewDataUrl)
        : visualTick.previewDataUrl
      if (imgSrc) {
        const img = $('#live-preview-img')
        const ph = $('#preview-placeholder')
        if (img) {
          img.src = imgSrc
          img.hidden = false
        }
        if (ph) ph.hidden = true
      }
    }

    const nowMs = Date.now()
    if (mediaSnap) {
      const syncRes = episode.syncMedia(mediaSnap, nowMs)
      if (syncRes.switched) {
        if (mediaSnap.title) share.title = mediaSnap.title
        pushFeed('cut', `새 영상 전환 → ${episode.current?.title || share.title}`)
      }
      if (mediaSnap.newCaptions?.length) {
        episode.ingestCaptions(mediaSnap.newCaptions, nowMs)
        for (const cue of mediaSnap.newCaptions) pushFeed('caption', cue.text)
      }
    }
    if (transcriptSnap?.completed?.length) {
      const added = episode.ingestWhisperLines(transcriptSnap.completed, nowMs)
      if (added > 0) {
        for (const line of transcriptSnap.completed) {
          const p = line.prosody?.length ? `[${line.prosody.join('·')}] ` : ''
          pushFeed('speech', `${p}${line.text}`)
        }
      }
    }
    if (visualTick) {
      const vRes = episode.ingestVisualTick(visualTick, nowMs)
      if (vRes.visualSwiped) pushFeed('cut', `스와이프 감지 → ${episode.current?.title || '새 릴스/쇼츠'}`)
      for (const line of visualTick.newOcrLines || []) pushFeed('ocr', line)
      if (vRes.sceneCut && !vRes.visualSwiped) pushFeed('cut', `장면 전환 (L1 ${visualTick.changeScore})`)
      else if (vRes.visualMotion) pushFeed('cut', `연속 동작 감지 (L1 ${visualTick.changeScore})`)
    }

    updateStatusUi()

    if (
      state.connected &&
      state.settings.proactiveEnabled &&
      !state.busy &&
      !state.proactiveBusy &&
      !state.speaking &&
      !($('#draft')?.value || '').trim()
    ) {
      const gate = episode.evaluateProactiveTrigger(nowMs)
      if (gate.allow) {
        void runProactiveCheck()
      }
    }
  } finally {
    share.tickBusy = false
  }
}

async function runProactiveCheck() {
  if (!state.share || state.busy || state.proactiveBusy || !state.connected) return
  const req = episode.prepareProactiveTurn()
  if (!req) return
  state.proactiveBusy = true
  const reqId = crypto.randomUUID()
  const startedAt = performance.now()
  try {
    const reply = await invoke('v2_proactive_check', {
      requestId: reqId,
      contentFormat: req.contentFormat,
      messages: req.messages,
      attachFrame: req.attachFrame,
      sinceFrameMs: req.sinceFrameMs,
      storyboardPanels: req.storyboardPanels,
    })
    if (!reply || reply.action !== 'speak' || !reply.message) {
      // ZERO DATA LOSS: mark only proactive watermark; keep all journal & frame history for user Q&A!
      episode.markProactiveSilent({
        maxJournalId: req.maxJournalId,
        newestFrameMs: reply?.newestFrameMs || 0,
      })
      return
    }
    if (state.busy || ($('#draft')?.value || '').trim()) return
    if (episode.isDuplicateDraft(reply.message)) {
      episode.markProactiveSilent({
        maxJournalId: req.maxJournalId,
        newestFrameMs: reply.newestFrameMs || 0,
      })
      return
    }

    episode.commitTurn(req.userTurnContent, reply.message, {
      isProactive: true,
      maxJournalId: req.maxJournalId,
      newestFrameMs: reply.newestFrameMs || 0,
      nowMs: Date.now(),
    })
    state.messages.push({ role: 'assistant', content: reply.message })
    const ms = Math.round(performance.now() - startedAt)
    const panels = reply.storyboardPanels || req.storyboardPanels
    const visNote = req.attachFrame ? ` · 스토리보드 ${panels}컷` : ''
    addMessageNode('assistant', reply.message, { meta: `먼저 말하기 · ${ms}ms${visNote}` })
    speakText(reply.message)
    void persistHistory()
  } catch {
    // Background proactive errors never interrupt user chat or erase uncommitted journal!
  } finally {
    state.proactiveBusy = false
  }
}

async function startWindowShare(source) {
  await stopWindowShare()
  await invoke('v2_reset_visual_sensing').catch(() => {})
  state.feedItems = []
  state.previewMode = 'live'
  renderFeed()
  const token = crypto.randomUUID()
  let audioActive = false
  try {
    await invoke('start_app_audio', {
      token,
      window: source.window,
      pid: source.pid,
      scope: 'app',
      language: 'auto',
      enableWhisper: true,
    })
    audioActive = true
  } catch (err) {
    toast('앱 소리 캡처 실패(화면·자막은 계속 동작): ' + String(err).slice(0, 80))
  }
  await invoke('v2_start_visual_stream', {
    window: source.window,
    pid: source.pid,
  }).catch(err => toast('5 FPS 시각 버퍼 시작 실패: ' + String(err).slice(0, 80)))

  episode.syncMedia({ title: source.title, contentFormat: 'general', playbackStatus: 'playing' }, Date.now())
  state.share = {
    token,
    window: source.window,
    pid: source.pid,
    title: source.title,
    audioActive,
    tickBusy: false,
    tickCount: 0,
    lastOcrSeq: 0,
    timer: setInterval(() => { void runSensingTick() }, 450),
  }
  pushFeed('cut', `5 FPS 연속 감지 시작 · ${source.title}`)
  updateStatusUi()
  setTimeout(() => { void runSensingTick({ forceOs: true }) }, 260)
  if (!state.connected) void ensureLocalModel()
  toast(`공유 시작 (5 FPS 링버퍼 + 스토리보드) · ${source.title.slice(0, 36)}`)
}

async function stopWindowShare() {
  const share = state.share
  if (!share) return
  clearInterval(share.timer)
  state.share = null
  state.lastVisualTick = null
  episode.endShare()
  await invoke('v2_stop_visual_stream').catch(() => {})
  await invoke('stop_app_audio', { token: share.token }).catch(() => {})
  await invoke('v2_reset_visual_sensing').catch(() => {})
  updateStatusUi()
}

async function submitChat() {
  const input = $('#draft')
  const text = (input?.value || '').trim()
  if (!text || state.busy) return
  if (!state.connected) {
    toast('로컬 모델 서버가 아직 준비 중입니다.')
    void ensureLocalModel()
    return
  }

  stopSpeech()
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
        messages: state.messages.slice(-16).map(m => ({ role: m.role, content: m.content })),
        userTurnContent: text,
        attachFrame: false,
        sinceFrameMs: 0,
        storyboardPanels: 0,
        includeFullLatest: false,
        maxJournalId: 0,
        contentFormat: 'general',
      }

  const startedAt = performance.now()
  try {
    const reply = await invoke('v2_chat_stream', {
      requestId: reqId,
      contentFormat: turn.contentFormat,
      messages: turn.messages,
      attachFrame: turn.attachFrame,
      sinceFrameMs: turn.sinceFrameMs,
      storyboardPanels: turn.storyboardPanels,
      includeFullLatest: turn.includeFullLatest,
      extraImageUrl: extraImage,
    })
    const finalText = String(reply || bubble.textContent || '').trim() || '응답을 받지 못했습니다.'
    bubble.textContent = finalText
    const ms = Math.round(performance.now() - startedAt)
    const fin = state.lastFinishedMeta
    const panels = fin?.storyboardPanels || 0
    const meta = document.createElement('span')
    meta.className = 'msg-meta'
    meta.textContent = `${displayModel()} · ${ms}ms${extraImage ? ' · 첨부 이미지' : (panels > 0 ? ` · 스토리보드 ${panels}컷${turn.includeFullLatest ? '+원본' : ''}` : (turn.attachFrame ? ' · 비전' : ' · KV 캐시'))}`
    body.append(meta)

    if (state.share) {
      episode.commitTurn(turn.userTurnContent, finalText, {
        isProactive: false,
        maxJournalId: turn.maxJournalId,
        newestFrameMs: fin?.newestFrameMs || 0,
        nowMs: Date.now(),
      })
    }
    state.messages.push({ role: 'assistant', content: finalText })
    speakText(finalText)
    void persistHistory()
  } catch (err) {
    bubble.textContent = `오류: ${String(err)}`
    bubble.style.color = '#b54036'
  } finally {
    episode.endAnswerTurn()
    state.busy = false
    state.requestId = null
    state.pendingBubble = null
    updateStatusUi()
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
    : '<p class="hint">공유 가능한 열린 창을 찾지 못했습니다. 유튜브 브라우저 창을 띄운 뒤 새로고침하세요.</p>'
  $('#overlay').innerHTML =
    '<div class="backdrop"><section class="modal-card" role="dialog" aria-label="화면 공유">' +
    '<header class="modal-head"><strong>함께 볼 창 선택 (유튜브 · 쇼츠 · 강의)</strong><button class="close-btn" data-action="close">×</button></header>' +
    `<div class="modal-body"><p class="hint">창을 선택하면 SMTC(재생시각) + UIA(유튜브 자막) + WinRT OCR + Whisper+DSP + 멀티프레임 비전이 즉시 연결됩니다.</p>${rows}</div>` +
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
      p.supportsAudio ? '<span class="tag">오디오</span>' : '',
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
    `<label class="field">mmproj GGUF 경로 (비워두면 HF 자동 포함 또는 같은 폴더/캐시 자동 탐색)<input id="set-mmproj" value="${escapeHtml(s.mmprojPath || '')}" spellcheck="false"></label>` +
    `<label class="field">LoRA 경로 (선택)<input id="set-lora" value="${escapeHtml(s.loraPath || '')}" spellcheck="false"></label>` +
    `<label class="field">로컬 llama-server 주소<input id="set-url" value="${escapeHtml(s.baseUrl)}" spellcheck="false"></label>` +
    `<label class="field">llama-server.exe 경로<input id="set-exe" value="${escapeHtml(s.serverExecutable)}" spellcheck="false"></label>` +
    `<label class="field">말투<select id="set-tone"><option value="casual"${s.companionTone !== 'polite' ? ' selected' : ''}>편한 반말 친구체</option><option value="polite"${s.companionTone === 'polite' ? ' selected' : ''}>담백한 해요체</option></select></label>` +
    `<label class="checkline"><input type="checkbox" id="set-proactive"${s.proactiveEnabled ? ' checked' : ''}>능동 먼저 말하기 켜기 (일시정지 시 자동 대기)</label>` +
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

  if (btn.id === 'settings-button') {
    void openSettingsModal()
    return
  }
  if (btn.id === 'connect-button') {
    void ensureLocalModel()
    return
  }
  if (btn.id === 'quick-share' || btn.dataset.action === 'open-share') {
    void openShareModal()
    return
  }
  if (btn.id === 'toggle-monitor-btn') {
    state.monitorVisible = !state.monitorVisible
    $('#workspace')?.classList.toggle('monitor-hidden', !state.monitorVisible)
    btn.setAttribute('aria-expanded', String(state.monitorVisible))
    return
  }
  if (btn.id === 'preview-mode-btn') {
    state.previewMode = state.previewMode === 'storyboard' ? 'live' : 'storyboard'
    updateStatusUi()
    void runSensingTick()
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
  if (btn.id === 'attach') {
    $('#file').click()
    return
  }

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
  if (action === 'toggle-share-audio' && state.share) {
    if (state.share.audioActive) {
      await invoke('stop_app_audio', { token: state.share.token }).catch(() => {})
      state.share.audioActive = false
    } else {
      try {
        await invoke('start_app_audio', {
          token: state.share.token,
          window: state.share.window,
          pid: state.share.pid,
          scope: 'app',
          language: 'auto',
          enableWhisper: true,
        })
        state.share.audioActive = true
      } catch (err) { toast(String(err)) }
    }
    updateStatusUi()
    return
  }
  if (action === 'clear-chat') {
    state.messages = []
    episode.resetAll()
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
      state.settings = await invoke('save_settings', { settings: next })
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
  diagTimer = setInterval(() => { void refreshDiagnostics() }, 8000)
  void ensureLocalModel()
}

window.addEventListener('beforeunload', () => {
  if (diagTimer) clearInterval(diagTimer)
})

init().catch(err => toast(String(err)))
