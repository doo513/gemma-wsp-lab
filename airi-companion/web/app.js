'use strict'

import { CompanionSession, WindowClock, insertFeedItem, formatClock, formatLabel } from './companion-session.mjs'
import { createLibrary } from './library.mjs'
import { WatchStudy, describeTools, toolOutcome } from './watch-study.mjs'
import { responderProfile } from './desktop-shell.mjs'

const $ = sel => document.querySelector(sel)
const invoke = window.__TAURI__?.core?.invoke
const listen = window.__TAURI__?.event?.listen
const profilePhoto = responderProfile(invoke)

const state = {
  settings: {
    baseUrl: 'http://127.0.0.1:9931/v1',
    apiKey: '',
    model: 'unsloth/gemma-4-E4B-it-GGUF:Q4_K_M',
    mmprojPath: '',
    serverExecutable: 'llama-server.exe',
    loraPath: '',
    userProfile: [],
    voiceEnabled: false,
    personaId: 'friend-casual',
    companionTone: 'casual',
    proactiveEnabled: true,
    beatObserverEnabled: true,
    videoChatterEnabled: false,
    auditReplayEnabled: true,
    asrFallbackMode: 'local_lazy',
    alwaysOnTop: false,
  },
  presets: [],
  personas: [],
  bridgeStatus: null,
  bridgeToken: '',
  extBridge: null, // { connected, site, url, title, isAd, watchable, captionActive, asrActive, timer, tickBusy, lastPreviewSeq }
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
  desktopWork: null, // { target: { hwnd, pid, exe, title, kind }, timer, busy, lastSnapshot }
  proactiveBusy: false,
  beatBusy: false,
  manualCropActive: false,
  selectingCrop: false,
  cropDrag: null,
  monitorVisible: true,
  feedCollapsed: false,
  theme: localStorage.getItem('airi_theme') || 'dark',
  lastVisualTick: null,
  lastFinishedMeta: null,
  lastLatencyLabel: '',
  userNearBottom: true,
}

const episode = new CompanionSession()
let study = null
function reportStudy(data) {
  if (data.stage==='complete') toast('관찰 평가 문항을 모두 마쳤습니다.')
  void invoke('watch_study',{data}).catch(e=>toast(String(e)))
}
// Serialize event, correction, checkpoint and delete operations across the IPC boundary.
let memoryWrites = Promise.resolve()
function queueMemory(command, payload) {
  memoryWrites = memoryWrites.then(async () => {
    const accepted=await invoke(command, payload)
    if (accepted===false && command==='memory_append_event') {
      updateMemoryBanner(await invoke('memory_status'))
      return false
    }
    if (command === 'memory_save_state_card') updateMemoryBanner(await invoke('memory_status'))
    return accepted!==false
  }).catch(err => {toast('기억 저장 실패 ' + String(err).slice(0,120));return false})
  return memoryWrites
}
let toastTimer = null
let warmPromise = null
let diagTimer = null
let lastFocus = null
let scrollRaf = 0

function applyTheme(theme) {
  const next = theme === 'light' ? 'light' : 'dark'
  state.theme = next
  document.documentElement.dataset.theme = next
  try { localStorage.setItem('airi_theme', next) } catch {}
  const btn = $('#theme-toggle-btn')
  if (btn) {
    btn.textContent = next === 'dark' ? '☀' : '🌙'
    btn.title = next === 'dark' ? '라이트 테마로 전환' : '다크 테마로 전환'
  }
}

function scheduleScrollToBottom(force = false) {
  const box = $('#messages')
  const scrollBtn = $('#scroll-bottom-btn')
  if (!box) return
  if (!force && !state.userNearBottom) {
    if (scrollBtn) scrollBtn.hidden = false
    return
  }
  if (scrollBtn) scrollBtn.hidden = true
  if (scrollRaf) return
  scrollRaf = requestAnimationFrame(() => {
    scrollRaf = 0
    box.scrollTop = box.scrollHeight
  })
}

function autoResizeDraft() {
  const ta = $('#draft')
  if (!ta) return
  ta.style.height = 'auto'
  ta.style.height = `${Math.min(108, Math.max(34, ta.scrollHeight))}px`
}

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

function isRemoteEndpoint(url = state.settings.baseUrl) {
  return /^https:\/\//i.test(String(url || '').trim())
}

function isLocalDualSlot() {
  return !isRemoteEndpoint() && /gemma-?4|qwen-?3/i.test(String(state.settings.model || ''))
}

function canUseConcurrentObserve() {
  return isRemoteEndpoint() || isLocalDualSlot()
}

function updateMemoryBanner(memStatus, restoredPayload = null) {
  const banner = $('#memory-banner')
  const titleEl = $('#memory-banner-title')
  const detailEl = $('#memory-banner-detail')
  if (!banner || !titleEl || !detailEl) return
  if (memStatus?.degradedRamOnly) {
    banner.hidden = false
    titleEl.textContent = '기억 저장소 RAM 전용 모드'
    detailEl.textContent = memStatus.lastError || '디스크 기록에 실패해 현재 세션은 RAM에서만 유지됩니다.'
    return
  }
  if (restoredPayload) {
    banner.hidden = false
    const skipNote = restoredPayload.corruptLinesSkipped > 0
      ? ` · 손상 라인 ${restoredPayload.corruptLinesSkipped}건 건너뜀`
      : ''
    const entCount = restoredPayload.stateCard?.entries?.length || 0
    titleEl.textContent = `이전 세션 기억 복원됨 (상태 ${entCount} · 기록 ${restoredPayload.totalEventsLoaded}건)`
    detailEl.textContent = `새 화면 확인 전까지 복원 상태로 표시됩니다${skipNote}.`
    return
  }
  if ((memStatus?.eventCount || 0) > 0 || (memStatus?.stateEntryCount || 0) > 0) {
    banner.hidden = false
    titleEl.textContent = `기억 저장 중 (상태 ${memStatus.stateEntryCount} · 기록 ${memStatus.eventCount}건)`
    detailEl.textContent = '기록.md 내보내기 또는 세션 1클릭 삭제가 가능합니다.'
    return
  }
  banner.hidden = true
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

function pushFeed(kind, text, positionMs=episode.current?.positionMs) {
  const clean = String(text || '').trim()
  if (!clean) return
  const clock = formatClock(positionMs ?? 0)
  insertFeedItem(state.feedItems, { kind, clock, epoch:episode.epoch, positionMs:positionMs ?? 0, text:clean.slice(0,140) })
  renderFeed()
}

function renderFeed() {
  const box = $('#sensing-feed')
  const countBadge = $('#feed-count')
  if (countBadge) countBadge.textContent = String(state.feedItems.length)
  if (!box) return
  if (!state.feedItems.length) {
    box.innerHTML = '<div class="feed-empty">화면 공유를 시작하면 실시간 인식 로그가 여기에 표시됩니다.</div>'
    return
  }
  const tagLabel = { caption: '자막', speech: '음성', ocr: 'OCR', cut: '화면', beat: '타임라인', check: '점검' }
  box.innerHTML = state.feedItems.slice(-30).map(item =>
    `<div class="feed-item"><span class="feed-tag ${item.kind}">${tagLabel[item.kind] || item.kind}</span><span class="feed-text"><span class="hint">${item.clock}</span> ${escapeHtml(item.text)}</span></div>`
  ).join('')
  box.scrollTop = box.scrollHeight
}

function addMessageNode(role, content, { streaming = false, error = false, meta = '', proactive = false } = {}) {
  const box = $('#messages')
  const empty = box.querySelector('.welcome-empty')
  if (empty) empty.remove()

  const wrap = document.createElement('div')
  wrap.className = `message ${role}${proactive ? ' proactive' : ''}`
  const body = document.createElement('div')
  body.className = 'message-body'

  const bubbleWrap = document.createElement('div')
  bubbleWrap.className = 'bubble-wrap'
  const bubble = document.createElement('div')
  bubble.className = 'bubble'
  bubble.textContent = content
  if (streaming && !content) bubble.dataset.waiting = 'true'
  if (error) bubble.style.color = 'var(--danger)'
  bubbleWrap.append(bubble)

  if (role === 'assistant') {
    const copyBtn = document.createElement('button')
    copyBtn.type = 'button'
    copyBtn.className = 'copy-btn'
    copyBtn.textContent = '복사'
    copyBtn.title = '내용 복사'
    copyBtn.addEventListener('click', async () => {
      try {
        await navigator.clipboard.writeText(bubble.textContent || '')
        copyBtn.textContent = '복사됨 ✓'
        copyBtn.classList.add('copied')
        setTimeout(() => {
          copyBtn.textContent = '복사'
          copyBtn.classList.remove('copied')
        }, 1500)
      } catch {}
    })
    bubbleWrap.append(copyBtn)
  }

  body.append(bubbleWrap)

  if (meta || proactive) {
    const m = document.createElement('span')
    m.className = 'msg-meta'
    if (proactive) {
      const tag = document.createElement('span')
      tag.className = 'proactive-tag'
      tag.textContent = '먼저 말하기'
      m.append(tag)
    }
    if (meta) {
      const txt = document.createElement('span')
      txt.textContent = meta
      m.append(txt)
    }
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
  scheduleScrollToBottom(role === 'user')
  if (streaming) state.pendingBubble = bubble
  return { bubble, body }
}

function renderAllMessages() {
  const box = $('#messages')
  box.innerHTML = ''
  if (!state.messages.length) {
    box.innerHTML =
      '<div class="welcome-empty">' +
      '<h2>AIRI Companion 준비됨</h2>' +
      '<p>브라우저에서 영상 탭을 연결하면 <strong>라이브는 실시간 화면</strong>을, 일반 영상은 <strong>주요 장면과 자막</strong>을 함께 봅니다. 확장에서 장면 관찰을 끄면 화면은 요청할 때만 확인합니다.</p>' +
      '<button type="button" class="btn primary" data-action="open-share">함께 볼 창 선택하기</button>' +
      '</div>'
    return
  }
  for (const m of state.messages) {
    addMessageNode(m.role, typeof m.content === 'string' ? m.content : String(m.content || ''), {
      proactive: Boolean(m.proactive),
    })
  }
}

function hasActiveVideoSource() {
  return Boolean(state.share || state.extBridge?.connected)
}

function updateStatusUi() {
  const dot = $('#input-status')
  const pillText = $('#model-pill-text')
  if (dot) {
    dot.dataset.connected = String(state.connected)
    dot.dataset.loading = String(Boolean(state.serverStarting && !state.connected))
  }
  const remote = isRemoteEndpoint()
  if (pillText) {
    pillText.textContent = state.connected
      ? `${displayModel()} · ${remote ? '프론티어 API' : '로컬 준비됨'}`
      : (state.serverStarting ? `${displayModel()} 연결 중…` : (remote ? `${displayModel()} · API 키 필요` : '로컬 모델 미연결'))
  }

  const vramPill = $('#vram-pill')
  if (vramPill) {
    const d = state.diagnostics
    if (remote) {
      vramPill.textContent = state.connected ? '클라우드 API ON' : '클라우드 API'
      vramPill.title = `${state.settings.baseUrl} · 모델: ${state.settings.model}`
    } else if (d && d.vramUsedMib != null && d.vramTotalMib != null) {
      const usedGb = (d.vramUsedMib / 1024).toFixed(1)
      const totalGb = (d.vramTotalMib / 1024).toFixed(1)
      vramPill.textContent = `VRAM ${usedGb}/${totalGb} GB`
      vramPill.title = `${d.gpuName || 'GPU'} · mmproj: ${d.mmprojResolved}`
    } else {
      vramPill.textContent = 'GPU 대기'
    }
  }

  const hint = $('#connect-hint')
  if (hint) {
    hint.hidden = state.connected || state.serverStarting
    const titleEl = $('#connect-hint-title') || hint.querySelector('strong')
    const p = hint.querySelector('p')
    const btn = $('#connect-button')
    if (remote) {
      if (titleEl) titleEl.textContent = '프론티어 API 연결이 필요합니다'
      if (p) p.textContent = state.connectionError || `설정에서 ${displayModel()} API 키를 입력한 뒤 저장하세요.`
      if (btn) btn.textContent = state.settings.apiKey?.trim() ? '연결 확인' : 'API 설정 열기'
    } else {
      if (titleEl) titleEl.textContent = '로컬 모델 서버가 꺼져 있습니다'
      if (p) p.textContent = state.connectionError || `로컬 멀티모달(${displayModel()}) 서버를 시작해 주세요.`
      if (btn) btn.textContent = '모델 시작'
    }
  }

  const shareBtn = $('#quick-share')
  const shareLabel = $('#share-label')
  const workBtn = $('#quick-work')
  const workLabel = $('#work-label')
  const workCard = $('#work-status-card')
  const liveControls = $('#share-live-controls')
  const livePill = $('#preview-live-pill')
  const quickChips = $('#quick-chips')
  const extActive = Boolean(state.extBridge?.connected)
  const awaiting = extActive && !state.extBridge.isAd && (!state.extBridge.watchable || !state.extBridge.ready)
  const paused = extActive && !awaiting && state.extBridge.paused
  const active = Boolean(state.share || extActive)
  const workActive = Boolean(state.desktopWork?.target)
  if (shareBtn) shareBtn.classList.toggle('active', active)
  if (shareLabel) {
    shareLabel.textContent = extActive
      ? (state.extBridge.isAd ? '확장 · 광고 차단' : awaiting ? '영상 입력 대기' : paused ? '일시정지' : state.extBridge.isLive ? '라이브 관찰 중' : '플랫폼 정보 수신')
      : (state.share ? (state.share.live ? '창 라이브 관찰' : '창 · 요청 시 화면') : '영상 공유')
  }
  if (workBtn) workBtn.classList.toggle('active', workActive)
  if (workLabel) workLabel.textContent = workActive ? '작업 관찰 중' : '작업 창'
  if (livePill) {
    livePill.hidden = !active
    livePill.querySelector('strong').textContent = extActive ? (state.extBridge.isAd ? 'AD' : awaiting ? '대기' : paused ? '정지' : state.extBridge.isLive ? 'LIVE' : 'VOD') : state.share?.live ? '창 LIVE' : '창'
  }
  const placeholder = $('#preview-placeholder')
  if (placeholder) {
    const vod = extActive && !state.extBridge.isLive
    const scenes = vod && state.extBridge.adaptiveVod
    if (vod || awaiting || state.extBridge?.isAd) {
      $('#live-preview-img').hidden = true
      placeholder.hidden = false
    }
    placeholder.querySelector('strong').textContent = state.extBridge?.isAd ? '광고 중 관찰 중단' : awaiting ? '영상 입력 대기' : paused ? '일시정지' : scenes ? '주요 장면과 자막 관찰 중' : vod ? '플랫폼 정보로 관찰 중' :
      state.share?.live || state.extBridge?.isLive ? '라이브 화면 수신 대기' : active ? '화면 요청 대기' : '함께 볼 창을 선택해 주세요'
    placeholder.querySelector('.hint').textContent = scenes ? '첫 화면과 바뀐 장면을 확인합니다.' : vod ? '일반 영상은 필요할 때만 화면을 한 장 받습니다.' : '라이브만 실시간 화면을 사용합니다.'
    placeholder.querySelector('button').hidden = active
  }
  if (quickChips) quickChips.hidden = !active && !workActive
  if (workCard) {
    workCard.hidden = !workActive
    if (workActive) {
      const snap = state.desktopWork.lastSnapshot
      const t = snap?.activeTarget || state.desktopWork.target
      const errCnt = Array.isArray(snap?.errors) ? snap.errors.length : 0
      if ($('#work-target-title')) $('#work-target-title').textContent = t?.title || '작업 창'
      if ($('#work-target-url')) $('#work-target-url').textContent = snap?.url || ''
      const errBadge = $('#work-error-badge')
      if (errBadge) {
        errBadge.textContent = errCnt > 0 ? `오류 ${errCnt}건` : '정상'
        errBadge.classList.toggle('has-error', errCnt > 0)
      }
    }
  }
  if (liveControls) {
    liveControls.hidden = !state.share
    const toggle = $('#window-live')
    toggle.textContent = state.share?.live ? '라이브 ON' : '라이브 OFF'
    toggle.setAttribute('aria-pressed',String(Boolean(state.share?.live)))
    toggle.classList.toggle('active',Boolean(state.share?.live))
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

  const sendBtn = $('#send-btn')
  if (sendBtn) {
    if (state.busy) {
      sendBtn.type = 'button'
      sendBtn.textContent = '중단'
      sendBtn.className = 'btn danger-solid send-btn'
      sendBtn.dataset.action = 'abort-chat'
    } else {
      sendBtn.type = 'submit'
      sendBtn.textContent = '전송'
      sendBtn.className = 'btn primary send-btn'
      delete sendBtn.dataset.action
    }
  }

  const pinBtn = $('#pin-top-btn')
  if (pinBtn) {
    pinBtn.classList.toggle('pinned', Boolean(state.settings.alwaysOnTop))
    pinBtn.setAttribute('aria-pressed', String(Boolean(state.settings.alwaysOnTop)))
    pinBtn.textContent = state.settings.alwaysOnTop ? '항상 위 ON' : '항상 위'
  }

  const chatterBtn = $('#chatter-toggle-button')
  if (chatterBtn) {
    chatterBtn.classList.toggle('active', Boolean(state.settings.videoChatterEnabled))
    chatterBtn.textContent = state.settings.videoChatterEnabled ? '영상 수다 ON' : '영상 수다 OFF'
  }
  const voiceBtn = $('#voice-toggle-button')
  if (voiceBtn) {
    voiceBtn.classList.toggle('active', Boolean(state.settings.voiceEnabled))
    voiceBtn.textContent = state.settings.voiceEnabled ? '음성 출력 ON' : '음성 출력 OFF'
  }
  const proBtn = $('#proactive-toggle-button')
  if (proBtn) {
    proBtn.classList.toggle('active', Boolean(state.settings.proactiveEnabled))
    proBtn.textContent = state.settings.proactiveEnabled ? '작업 제안 ON' : '작업 제안 OFF'
  }

  const ep = episode.current
  const fmtBadge = $('#episode-format-badge')
  const audioKindPill = $('#audio-kind-pill')
  const titleEl = $('#episode-title-text')
  const statPlay = $('#stat-playback')
  const progressFill = $('#playback-progress-fill')
  const statLatency = $('#stat-latency')
  const statKf = $('#stat-keyframes')
  const statMotion = $('#stat-motion')

  if (!active) {
    if (fmtBadge) fmtBadge.textContent = '대기 중'
    if (audioKindPill) audioKindPill.textContent = '무음'
    if (titleEl) titleEl.textContent = '공유 대기 중'
    if (statPlay) statPlay.textContent = '00:00'
    if (progressFill) progressFill.style.width = '0%'
    if (statLatency) statLatency.textContent = state.lastLatencyLabel || '대기'
    if (statKf) statKf.textContent = '0장 · 0줄'
    if (statMotion) statMotion.textContent = '대기'
    if ($('#live-preview-img')) $('#live-preview-img').hidden = true
    if ($('#preview-placeholder')) $('#preview-placeholder').hidden = false
  } else {
    if (fmtBadge) {
      fmtBadge.textContent = extActive
        ? (state.extBridge?.isAd ? '광고 차단' : (ep?.isLive ? '라이브 · 실시간 화면' : (state.extBridge?.adaptiveVod?'일반 영상 · 주요 장면':'일반 영상 · 플랫폼 우선')))
        : (state.share?.live ? '실시간 화면' : state.manualCropActive ? '고정 영역' : formatLabel())
    }
    if (audioKindPill) {
      if (extActive) {
        audioKindPill.textContent = state.extBridge?.captionActive
          ? '자막 수신'
          : (state.extBridge?.asrActive ? (episode.lastUtteranceAt && Date.now()-episode.lastUtteranceAt<12000?'전사 수신':'전사 대기 · 소리 확인') : '자막 대기')
      } else {
        const kindMap = { speech: '말소리', music: '음악', sfx: '효과음', silent: '무음' }
        audioKindPill.textContent = state.share?.audioActive ? (kindMap[episode.audioKind] || '수신 중') : '음소거'
      }
    }
    if (titleEl) titleEl.textContent = ep?.title || state.extBridge?.title || state.share?.title || '공유 중'
    const playGlyph = ep?.playbackStatus === 'paused' ? '⏸' : '▶'
    const clock = ep?.durationMs > 0
      ? `${formatClock(ep.positionMs)} / ${formatClock(ep.durationMs)}`
      : formatClock(ep?.positionMs || 0)
    if (statPlay) statPlay.textContent = `${playGlyph} ${ep?.isLive || state.share?.useElapsed ? '관찰 경과 ' : ''}${clock}`
    if (progressFill) {
      const pct = ep?.durationMs > 0 ? Math.min(100, Math.max(0, (ep.positionMs / ep.durationMs) * 100)) : 0
      progressFill.style.width = `${pct.toFixed(1)}%`
    }
    if (statLatency) statLatency.textContent = state.lastLatencyLabel || '준비됨'
    const vt = extActive && !state.extBridge.isLive ? null : state.lastVisualTick
    if (statKf) {
      const mb = vt?.retainedImageBytes ? ` (${(vt.retainedImageBytes / (1024 * 1024)).toFixed(1)}MB)` : ''
      const beats = episode.beatLog.length ? ` · 일지 ${episode.beatLog.length}건` : ''
      const bridge=state.extBridge
      const chatStats=bridge?.chatStats
      const channel={off:'꺼짐',absent:'창 없음',waiting:'대기',loading:'로딩',inaccessible:'접근 제한',
        delayed:'다시보기 구간',replay:'다시보기',stale:'연결 변경',policy:'협상 대기',paused:'중지',unknown:'상태 미확인'}
      const chat=extActive && bridge.isLive ? ' · 채팅 '+(bridge.chatState==='ready'
        ? (chatStats?.retained||0)+'건 보관' : channel[bridge.chatState]||'상태 미확인') : ''
      statKf.title=chat && chatStats ? '시청자 채팅 · 감지 '+chatStats.detected+' · 전송 '+chatStats.forwarded+
        ' · 수락 '+chatStats.accepted+' · 제외 '+(chatStats.skipped+chatStats.rejected)+' · 만료·교체 '+chatStats.evicted+
        ' · 최대 3분 / 256건 / 48 KiB' : ''
      statKf.textContent = `${extActive ? Math.max(0,(state.extBridge.framesReceived||0)-(state.extBridge.frameBase||0)) : vt?.keyframeCount ?? 0}장${mb}${beats} · ${episode.speechArchive.length}줄${chat}`
    }
    const mot = vt?.motion
    const dimTag = vt?.cropWidth && vt?.cropHeight ? ` · ${vt.cropWidth}×${vt.cropHeight}` : ''
    if (statMotion) {
      const frame=state.extBridge?.lastFrameInput
      statMotion.title=frame ? [frame.provider,frame.binary?'JPEG 바이너리':'JPEG Base64',
        frame.rvfc?'표시 프레임 시각':'플레이어 시각',frame.ingressAgeMs+'ms 후 수신'].join(' · ') : ''
      if (extActive && !state.extBridge.isLive) statMotion.textContent = state.extBridge.adaptiveVod?'장면 변화 감지':'요청 시 한 장'
      else if (mot?.kind === 'cut') statMotion.textContent = `컷 전환${dimTag}`
      else if (mot?.kind === 'motion') statMotion.textContent = `움직임${dimTag}`
      else if (mot?.kind === 'still') statMotion.textContent = `정지${dimTag}`
      else if (vt?.sceneCut) statMotion.textContent = `컷 전환${dimTag}`
      else if (vt?.visualMotion) statMotion.textContent = `변화${dimTag}`
      else statMotion.textContent = vt ? `안정${dimTag}` : '스캔 중'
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

const library=createLibrary({invoke,episode,state,notify:toast,flush:()=>memoryWrites,
  activate:async snapshot=>{
    if(snapshot){
      stopSpeech()
      const media=episode.current && {...episode.current,playbackGen:episode.playbackGen}
      if(state.threadId){
        state.drafts??=new Map()
        state.drafts.set(state.threadId,$('#draft').value)
      }
      state.threadId=snapshot.id
      state.feedItems=[]
      state.toneFloorIndex=0
      state.messages=snapshot.messages
      state.attachment=null
      $('#attachment-chip').hidden=true
      $('#draft').value=state.drafts?.get(snapshot.id)||''
      autoResizeDraft()
      episode.resetAll()
      episode.ledger.reset(snapshot.id)
      if(snapshot.restored)episode.ledger.restoreSessionPayload(snapshot.restored)
      if(media){
        episode.syncMedia({...media})
        if(state.extBridge){
          state.extBridge.frameBase=state.extBridge.framesReceived||0
          state.extBridge.ready=false
          state.extBridge.readyAt=Date.now()+1000
        }else logSource()
        state.lastVisualTick=null
      }
      renderFeed()
      const status=await invoke('memory_status')
      updateMemoryBanner(status,snapshot.restored)
      updateStatusUi()
    }
    renderAllMessages()
    scheduleScrollToBottom(true)
  },
  async removeSession(){
    if(state.busy||state.beatBusy||hasActiveVideoSource()||state.desktopWork)throw Error('공유와 응답을 종료한 뒤 세션 기억을 삭제하세요.')
    const sid=episode.ledger.sessionId
    await memoryWrites
    await invoke('agent_cancel',{requestId:null,reset:true})
    await invoke('memory_delete_session',{sessionId:sid})
    await invoke('library',{op:'select',data:{id:sid}})
    episode.ledger.reset(sid)
    state.feedItems=[];renderFeed()
    updateMemoryBanner(await invoke('memory_status'))
  },
  async exportSession(){const path=await invoke('memory_export_markdown');$('#lib-status').textContent='내보낸 위치 · '+String(path).slice(0,220)}
})
function persistHistory(){return library.save()}
function logSource(){
  if(!episode.current)return
  episode.ledger.appendEvent({source:'media',eventType:'start',captureMeta:{axis:episode.current.isLive?'watch':'media'},appOrUrl:episode.storageKey(),summary:episode.current.title,
    mediaPositionMs:episode.current.positionMs,playbackGen:episode.playbackGen})
}

async function ensureLocalModel() {
  if (state.connected) return true
  if (warmPromise) return warmPromise
  const remote = isRemoteEndpoint()
  if (remote && !String(state.settings.apiKey || '').trim()) {
    state.connectionError = `프론티어 API(${displayModel()}) 키가 비어 있습니다. 설정에서 API 키를 입력해 주세요.`
    updateStatusUi()
    return false
  }
  state.serverStarting = true
  state.connectionError = ''
  updateStatusUi()
  warmPromise = (async () => {
    try {
      if (remote) {
        const models = await invoke('check_connection')
        state.connected = true
        state.serverOwned = false
        state.connectionError = ''
        if (!state.settings.model && models.length) {
          state.settings.model = models[0]
        }
        toast(`프론티어 API 연결 완료 · ${displayModel()}`)
        void refreshDiagnostics()
        return true
      }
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
  if (state.switching || !share || share.tickBusy || share.changingMode) return
  const mode = share.mode
  share.tickBusy = true
  share.tickCount += 1
  const pollOsAndAudio = forceOs || share.tickCount % 3 === 1
  const pollAudio = forceOs || share.tickCount % 2 === 1
  // Whisper archive powers >18s past-recall only; polling every ~2.25s (5 ticks) cuts IPC by 60%!
  const pollSpeech = share.audioActive && (forceOs || share.tickCount % 5 === 1)
  try {
    const [visualTick, mediaSnap, audioStatus, transcriptSnap] = await Promise.all([
      invoke('v2_poll_visual_summary', {
        sincePreviewSeq: share.lastPreviewSeq,
        includePreview: state.monitorVisible,
      }).catch(() => null),
      pollOsAndAudio
        ? invoke('poll_os_media_state', { window: share.window, windowTitle: share.title }).catch(() => null)
        : Promise.resolve(null),
      pollAudio && share.audioActive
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
    if (state.switching||state.share !== share || mode !== share.mode) return
    if (share.live && visualTick?.windowLiveActive === false) {
      await setWindowLive(share,false)
      toast('창이 바뀌어 연속 화면 입력을 멈췄습니다.')
      return
    }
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
      const stableId = mediaSnap.videoId || ''
      const changed = (share.mediaId && stableId && share.mediaId !== stableId) ||
        (share.mediaTitle && mediaSnap.title && share.mediaTitle !== mediaSnap.title && (!stableId || !share.mediaId))
      if (changed) {
        share.clock.reset()
        if (share.live) await setWindowLive(share,false)
      }
      if (stableId || changed) share.mediaId = stableId
      if (mediaSnap.title) share.mediaTitle=mediaSnap.title
      const clock=share.clock.sample(mediaSnap,share.live)
      share.useElapsed=clock.useElapsed
      const syncRes = episode.syncMedia({...mediaSnap,isLive:share.live,
        videoId:share.mediaId, positionMs:clock.positionMs, durationMs:clock.durationMs}, nowMs)
      if (syncRes.switched) {
        mediaSwitched = true
        // Barge-in #2: Media switch immediately stops TTS, aborts ANY in-flight generation, and clears KV media cache!
        stopSpeech()

    await invoke('agent_cancel',{requestId:null, reset:true}).catch(()=>{})
        if (mediaSnap.title) share.title = mediaSnap.title
        pushFeed('cut', `새 미디어 전환 → ${episode.current?.title || share.title}`)
      }
      // P2 temporal awareness: sync playback position & detect rewind/seek/resume into Rust keyframe + audio rings!
      if (episode.current) {
        const isPlaying = episode.current.playbackStatus !== 'paused' && episode.current.playbackStatus !== 'stopped'
        const syncedEpisode = episode.current
        await invoke('v2_sync_playback_clock', {
          episodeId: episode.current.episodeId,
          positionMs: Number(episode.current.positionMs || 0),
          durationMs: Number(episode.current.durationMs || 0),
          isPlaying,
          elapsedClock:share.useElapsed,
        })
          .then(res => {
            if (episode.current !== syncedEpisode) return
            if (res?.jump === 'rewind' || res?.jump === 'seek_forward') {
              episode.notePlaybackJump(res.playbackGen, res.jump, Date.now())
              if (state.share?.audioActive) {
                void invoke('app_audio_mark_seek', { token: state.share.token }).catch(() => {})
              }
              void invoke('agent_cancel',{requestId:null,reset:false}).catch(() => {})
              pushFeed('cut', `재생 시점 ${res.jump === 'rewind' ? '되감기' : '이동'} → ${formatClock(episode.current?.positionMs || 0)}`)
            } else {
              if (res?.playbackGen && episode.playbackGen!==res.playbackGen) {
                episode.notePlaybackJump(res.playbackGen)
              }
              if (res?.resumed) {
                if (state.share?.audioActive) {
                  void invoke('app_audio_mark_seek', { token: state.share.token }).catch(() => {})
                }
                pushFeed('cut', `재생 재개 → ${formatClock(episode.current?.positionMs || 0)}`)
              }
            }
          })
          .catch(() => {})
      }
    }
    if (state.share !== share) return
    if (share.useElapsed && episode.current) episode.current.positionMs = share.clock.tick(share.clock.playing)
    if (audioStatus) {
      episode.audioKind = audioStatus.kind || 'silent'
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
      const vRes = episode.ingestVisualTick(visualTick, nowMs)
      if (vRes.sceneCut) pushFeed('cut', `장면 전환 (타일 ${visualTick.tileMaxScore})`)
    }

    updateStatusUi()

    void scheduleObservation()
  } finally {
    share.tickBusy = false
  }
}

async function runExtensionBridgeTick() {
  const ext = state.extBridge
  if (!ext || !ext.connected || ext.tickBusy) return
  ext.tickBusy = true
  try {
    if (!ext.isAd&&ext.watchable)episode.refreshClock()
    if (!ext.isLive) {
      if (!ext.isAd && ext.watchable) void scheduleObservation()
      updateStatusUi()
      return
    }
    const visualTick = await invoke('v2_poll_visual_summary', {
      sincePreviewSeq: ext.lastPreviewSeq || 0,
      includePreview: state.monitorVisible,
    }).catch(() => null)
    if (state.extBridge !== ext) return
    const nowMs = Date.now()
    if (visualTick) {
      state.lastVisualTick = visualTick
      if (Number.isFinite(visualTick.previewSeq)) {
        ext.lastPreviewSeq = visualTick.previewSeq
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
      if (!ext.isAd && ext.watchable) {
        const vRes = episode.ingestVisualTick(visualTick, nowMs)
        if (vRes.sceneCut) pushFeed('cut', '브라우저 영상 장면 전환')
      }
    }
    updateStatusUi()

    if (!ext.isAd && ext.watchable) void scheduleObservation()
  } finally {
    ext.tickBusy = false
  }
}

async function handleWsIngestStatus(payload) {
  if (!payload || payload.connectionSeq < (state.bridgeStatus?.connectionSeq || 0)) return
  state.bridgeStatus = payload
  if (payload.connected) {
    if (state.extBridge && payload.connectionSeq && payload.connectionSeq !== state.extBridge.connectionSeq) {
      study?.detach()
      clearInterval(state.extBridge.timer)
      episode.detachBridge(state.extBridge.shareId)
      state.extBridge = null
      stopSpeech()
      void invoke('agent_cancel',{requestId:null,reset:true}).catch(()=>{})
    }
    // Exclusive Input: immediately shut down any OS GDI/WASAPI share loop when extension connects!
    if (state.share) {
      await stopWindowShare({ keepVisualReset: false })
      pushFeed('cut', '브라우저 확장 직결 감지 → OS GDI/Whisper 캡처 자동 종료 (상호 배타 모드)')
    }
    if (!state.extBridge) {
      state.extBridge = {
        ...payload,
        tickBusy: false,
        lastPreviewSeq: 0,
        timer: setInterval(() => { void runExtensionBridgeTick() }, 1400),
      }
      pushFeed('cut', `브라우저 확장 연결됨 (${payload.bridgeVersion || payload.client || 'MV3'} · 영상 입력 대기)`)
      toast('브라우저에 연결했습니다. 재생 정보와 선택한 입력 방식을 확인하고 있습니다.')
      if (!state.connected) void ensureLocalModel()
    } else {
      Object.assign(state.extBridge, payload)
    }
  } else if (state.extBridge) {
    study?.detach()
    clearInterval(state.extBridge.timer)
    episode.detachBridge(state.extBridge.shareId)
    state.extBridge = null
    stopSpeech()

    await invoke('agent_cancel',{requestId:null, reset:true}).catch(()=>{})
    pushFeed('cut', '브라우저 확장 연결 종료 (OS 캡처 폴백 사용 가능)')
  }
  updateStatusUi()
}

async function handleWsIngestMedia(payload) {
  if (!payload || state.switching || !state.extBridge ||
      payload.connectionSeq!==state.extBridge.connectionSeq) return
  if (state.extBridge) {
    state.extBridge.adaptiveVod = !!payload.adaptiveVod && !isRemoteEndpoint()
    state.extBridge.site = payload.site
    state.extBridge.url = payload.url
    state.extBridge.title = payload.title
    state.extBridge.isLive = Boolean(payload.isLive)
    state.extBridge.isAd = Boolean(payload.isAd)
    state.extBridge.watchable = Boolean(payload.watchable)
    state.extBridge.paused = payload.playbackStatus !== 'playing'
  }
  if (payload.isAd || !payload.watchable) {
    if(episode.current)episode.current.playbackStatus='paused'
    study?.detach()
    updateStatusUi()
    return
  }
  const nowMs = Date.now()
  const ext=state.extBridge
  if(ext.pendingId!==payload.videoId){
    ext.pendingId=payload.videoId
    ext.ready=!!payload.playerReady && (payload.site==='web' ||
      (episode.detached?.shareId===payload.shareId && episode.detached?.current.videoId===payload.videoId))
    ext.readyAt=nowMs+2200
    ext.frameBase=ext.framesReceived||0
    ext.previousTitle=episode.current?.title
    ext.previousId=episode.current?.videoId
    state.lastVisualTick=null
    $('#live-preview-img').hidden=true
    $('#preview-placeholder').hidden=false
    state.feedItems=[];renderFeed()
  }
  if(!ext.ready && payload.title && nowMs>=ext.readyAt &&
      (payload.title!==ext.previousTitle||payload.videoId===ext.previousId||nowMs-ext.readyAt>8000)){
    ext.ready=true
  }
  const syncRes = episode.syncMedia({
    title: payload.title,
    artist: payload.artist,
    videoId: payload.videoId, shareId:payload.shareId, playbackGen:payload.playbackGen, chapter:payload.chapter,
    batchedLive:!!payload.isLive && !isRemoteEndpoint() && !!payload.shareId,
    adaptiveVod:ext.adaptiveVod,frameEpoch:payload.frameEpoch,connectionSeq:payload.connectionSeq,
    isShorts: Boolean(payload.isShorts),
    isLive: Boolean(payload.isLive),
    durationMs: Number(payload.durationMs || 0),
    positionMs: Number(payload.positionMs || 0),
    playbackRate:Number(payload.playbackRate || 1),sampledAtMs:payload.sampledAtMs,
    playbackStatus: payload.playbackStatus || 'playing',
  }, nowMs)
  if (syncRes.switched) {
    episode.playbackGen=payload.playbackGen||1
    stopSpeech()

    await invoke('agent_cancel',{requestId:null, reset:true}).catch(()=>{})
    if(state.extBridge!==ext)return
    pushFeed('cut', `확장 미디어 전환 → ${episode.current?.title || payload.title}`)
  }
  if (payload.jump === 'rewind' || payload.jump === 'seek_forward') {
    if(episode.playbackGen!==payload.playbackGen) episode.notePlaybackJump(payload.playbackGen || 1, payload.jump, nowMs)
    void invoke('agent_cancel',{requestId:null,reset:false}).catch(() => {})
    pushFeed('cut', `확장 시점 ${payload.jump === 'rewind' ? '되감기' : '이동'} → ${formatClock(payload.positionMs || 0)}`)
  } else if (payload.resumed) {
    pushFeed('cut', `재생 재개 → ${formatClock(payload.positionMs || 0)}`)
  }
  if(ext.ready && ext.logged!==episode.current?.episodeId){
    ext.logged=episode.current?.episodeId
    logSource()
  }
  if (study) {
    const active = !isRemoteEndpoint() && state.settings.beatObserverEnabled && state.connected
    if (!active) study.detach()
    else void study.update({...payload,runId:episode.current?.episodeId}, state, q=>submitChat(q,true), reportStudy)
  }
  updateStatusUi()
}

function handleWsIngestCaption(payload) {
  if (!payload || payload.kind==='chat' || !payload.text || state.switching || !state.extBridge?.watchable || state.extBridge?.isAd ||
      (payload.videoId && payload.videoId!==episode.current?.videoId)) return
  // Cue start time belongs to the transcript and must never seek the player clock.
  const added = episode.ingestCaptionLine({
    kind: payload.kind || 'caption',
    text: payload.text,
    author: payload.author || null,
    mediaPosMs: payload.mediaPosMs ?? null,
    endMs:payload.endMs,
    wallMs: payload.wallMs || Date.now(),
  })
  if (added) {
    pushFeed(payload.kind==='asr'?'speech':'caption',payload.text,payload.mediaPosMs)
    void scheduleObservation()
  }
}

function handleWsIngestVodIndex(payload) {
  if (!payload) return
  const ok = episode.ingestVodIndex({
    videoId: payload.videoId || '',
    title: payload.title || '',
    channel: payload.channel || '',
    description: payload.description || '',
    chapters: payload.chapters || [],
    segments: payload.segments || [],
    wallMs: payload.wallMs || Date.now(),
  })
  if (ok) {
    const segCnt = Array.isArray(payload.segments) ? payload.segments.length : 0
    const chapCnt = Array.isArray(payload.chapters) ? payload.chapters.length : 0
    pushFeed('beat', `VOD 사전 인덱싱 완료 (챕터 ${chapCnt} · 스크립트 ${segCnt}줄 · 주기적 이미지 호출 OFF)`)
  }
}

async function scheduleObservation() {
  if (state.switching || (state.extBridge&&!state.extBridge.ready) || !state.connected || state.beatBusy || !state.settings.beatObserverEnabled ||
      (!canUseConcurrentObserve() && (state.busy || state.proactiveBusy))) return
  if(state.extBridge){
    if(!state.extBridge.watchable||state.extBridge.isAd)return
    episode.refreshClock()
  }
  const sample = episode.takeObservation(Date.now(),state.busy||state.proactiveBusy,performance.now())
  if (!sample) return
  state.beatBusy = true
  try {
    await memoryWrites
    if (sample.epoch!==episode.epoch || state.switching) return
    const result = await invoke('agent_observe', {
      requestId: crypto.randomUUID(), scope: sample.scope, platform: sample.platform,
      allowSuggestion: Boolean(state.settings.videoChatterEnabled && !state.busy),
    })
    if (!episode.commitObservation(sample,result)) return
    const label = { live:'라이브', scene:'주요 장면', platform:'플랫폼', requested:'요청 화면', window:'요청한 창 화면',
      window_info:'창 정보·전사', window_live:'창 라이브' }[result.input] || result.input
    if(result.frameRequested){
      const reason={busy:'이전 화면 처리 중',stale:'재생 시점 변경',restricted:'접근 제한',outside:'영상 영역 확인 불가',timeout:'시간 초과'}
      pushFeed('check',result.frameReturned?'관찰자 요청 · 화면 1장 수신':
        '관찰자 요청 · '+(reason[result.frameError]||'화면 미수신'),sample.positionMs)
    }
    for(const row of result.entries||[result]){
      pushFeed('beat', (row.channel==='speech_summary'?(row.extract?'발화 원문':'발화 요약'):label) + ' · ' + row.summary,row.mediaPosMs??sample.positionMs)
    }
    if(result.missingFrameIds?.length)pushFeed('check','상황일지 미완성 · '+result.missingFrameIds.length+'장',sample.positionMs)
    if (result.memory) updateMemoryBanner(result.memory)
    if (result.suggestion && sample.epoch===episode.epoch && state.settings.videoChatterEnabled &&
        !state.busy && !state.proactiveBusy && !state.speaking && !$('#draft').value.trim() &&
        Date.now()-episode.lastSpeech>20000 && Date.now()-episode.lastUserTurnAtMs>5000 &&
        result.suggestion!==episode.lastRemark && !state.extBridge?.isAd) {
      void considerRemark(sample,result)
    }
  } catch (err) {
    if(!String(err).includes('__ABORTED__'))pushFeed('cut','관찰 지연 · '+String(err).slice(0,130))
    episode.failObservation(sample)
  } finally {
    state.beatBusy=false
    updateStatusUi()
  }
}

async function considerRemark(sample,result) {
  state.proactiveBusy=true
  try {
    const message=await invoke('agent_react',{requestId:crypto.randomUUID(),summary:result.summary,suggestion:result.suggestion})
    if (!message || sample.epoch!==episode.epoch || state.busy || state.speaking ||
        $('#draft').value.trim() || !state.settings.videoChatterEnabled || state.extBridge?.isAd ||
        sample.at<episode.lastUserTurnAtMs || episode.beatLog.at(-1)?.seq!==result.seq) return
    episode.lastSpeech=Date.now()
    episode.lastRemark=result.suggestion
    state.messages.push({role:'assistant',content:message,proactive:true})
    episode.commitTurn('',message)
    addMessageNode('assistant',message,{proactive:true,meta:'함께 보기'})
    if(episode.lastUtteranceAt && Date.now()-episode.lastUtteranceAt>3500 && Date.now()-sample.at<12000) speakText(message)
    void persistHistory()
  } catch (err) {
    if (!String(err).includes('__ABORTED__')) pushFeed('cut','제안 처리 실패 · '+String(err).slice(0,100))
  } finally {
    state.proactiveBusy=false
  }
}

async function runVerifyImagePipeline() {
  if (!state.connected) {
    toast('먼저 프론티어 API 키를 설정하거나 로컬 모델을 연결해 주세요.')
    if (isRemoteEndpoint() && !state.settings.apiKey?.trim()) {
      void openSettingsModal()
    } else {
      void ensureLocalModel()
    }
    return
  }
  if (!hasActiveVideoSource()) {
    toast('먼저 "영상 공유"로 창을 선택하거나 브라우저 확장을 연결한 뒤 이미지 점검을 눌러 주세요.')
    return
  }
  toast('실제 캡처 이미지 전달 및 모델 인식 점검 중…')
  pushFeed('check', '이미지 파이프라인 자가 점검 시작…')
  try {
    const res = await invoke('v2_verify_image_pipeline', { testImageDataUrl: null })
    const dims = Array.isArray(res.jpegDims) ? `${res.jpegDims[0]}×${res.jpegDims[1]}` : '알 수 없음'
    const kb = (Number(res.jpegBytes || 0) / 1024).toFixed(1)
    const header = [
      res.ok ? '✓ 이미지 전달·인식 정상' : '✗ 이미지 점검 실패',
      `JPEG ${res.jpegMagicValid ? '유효' : '손상'} (${dims}, ${kb}KB)`,
      `${res.isRemoteApi ? '프론티어 API' : '로컬'} · ${res.model} · ${res.wallMs}ms`,
    ].join(' | ')
    const bodyText = `${header}\n\n[모델 판독 결과]\n${res.modelReply || '(응답 없음)'}${res.replayDir ? `\n\n[저장된 리플레이]\n${res.replayDir}` : ''}`
    addMessageNode('assistant', bodyText, {
      meta: `이미지 자가 점검 · frame #${res.frameId} · ${dims} · ${res.wallMs}ms`,
    })
    pushFeed('check', `${res.ok ? 'PASS' : 'FAIL'} · ${dims} (${kb}KB) · ${res.wallMs}ms`)
    toast(res.ok ? `이미지 점검 통과 (${dims}, ${res.wallMs}ms)` : '이미지 점검 실패')
  } catch (err) {
    const msg = String(err || '')
    pushFeed('check', `점검 오류: ${msg.slice(0, 88)}`)
    addMessageNode('assistant', `이미지 파이프라인 점검 실패: ${msg}`, { error: true })
    toast('이미지 점검 실패: ' + msg.slice(0, 64))
  }
}

async function runAgentInterventionCheck(nowMs, userTyping) {
  if (!state.connected || state.busy || state.proactiveBusy || state.speaking || userTyping || !state.settings.proactiveEnabled) return
  const decision = episode.policy.evaluate({nowMs,userTyping,inAnswerTurn:state.busy,
    lastUserTurnAtMs:episode.lastUserTurnAtMs,videoChatterEnabled:false})
  if(decision.decision==='propose_help' && decision.errorSignal) await runDesktopProposal(decision.errorSignal)
}

async function runDesktopProposal(errorSignal) {
  if (!state.desktopWork?.target || state.busy || state.proactiveBusy || !state.connected) return
  const req = {targetHwnd:state.desktopWork.target.hwnd,errorFingerprint:errorSignal.fingerprint,
    messages:[{role:'user',content:'허용된 작업 창에서 반복된 오류를 설명하고 도움을 제안해라. 직접 실행하지 마라. 관찰 자료: '+errorSignal.summary}]}
  state.proactiveBusy = true
  const reqId = crypto.randomUUID()
  const startedAt = performance.now()
  try {
    const reply = await invoke('v2_desktop_propose_help', {
      requestId: reqId,
      targetHwnd: req.targetHwnd,
      errorFingerprint: req.errorFingerprint,
      messages: req.messages,
    })
    if (!reply || reply.action !== 'speak' || !reply.message) return
    if (state.busy || ($('#draft')?.value || '').trim()) return

    // Mark notified AFTER proposal actually succeeds so aborted/failed calls don't drop the error forever!
    episode.policy.markErrorNotified(errorSignal.fingerprint, Date.now())
    episode.commitTurn('',reply.message)
    state.messages.push({ role: 'assistant', content: reply.message, proactive: true })
    const ms = Math.round(performance.now() - startedAt)
    const { body } = addMessageNode('assistant', reply.message, {
      proactive: true,
      meta: `작업 오류 1회 제안 · ${ms}ms`,
    })
    const card = document.createElement('div')
    card.className = 'action-approval-card'
    card.innerHTML =
      `<div class="action-approval-head">감지된 실제 작업 오류 (${escapeHtml(errorSignal.category)})</div>` +
      `<div class="action-approval-detail">${escapeHtml(errorSignal.summary)}</div>` +
      '<div class="action-approval-btns">' +
      '<button type="button" class="btn primary" data-action="inspect-work-now">작업 화면 확인해 줘</button>' +
      '<button type="button" class="btn" data-action="dismiss-proposal">괜찮아, 무시</button>' +
      '</div>'
    body.append(card)
    scheduleScrollToBottom(false)
    pushFeed('cut', `작업 오류 1회 제안 발송 (${errorSignal.category})`)
    speakText(reply.message)
    void persistHistory()
  } catch (err) {
    const msg = String(err || '')
    if (msg && !msg.includes('__ABORTED__')) {
      pushFeed('cut', `작업 오류 제안 실패: ${msg.slice(0, 72)}`)
    }
  } finally {
    state.proactiveBusy = false
  }
}

async function pollDesktopWorkTick() {
  const dw = state.desktopWork
  if (!dw || dw.busy) return
  dw.busy = true
  try {
    const snap = await invoke('desktop_poll_snapshot', { hwnd: dw.target.hwnd }).catch(() => null)
    if (state.desktopWork !== dw || !snap) return
    dw.lastSnapshot = snap
    const nowMs = Date.now()
    episode.ingestDesktopSnapshot(snap, nowMs)
    if (snap.errors?.length) {
      pushFeed('ocr', `작업 창 오류 감지: ${snap.errors[0].summary.slice(0, 80)}`)
    }
    updateStatusUi()
    const userTyping = Boolean(($('#draft')?.value || '').trim())
    void runAgentInterventionCheck(nowMs, userTyping)
  } finally {
    dw.busy = false
  }
}

async function startDesktopWorkObserver(source) {
  await stopDesktopWorkObserver()
  const target = {
    hwnd: source.window,
    pid: source.pid,
    exe: source.exe || 'browser',
    title: source.title || '작업 창',
    kind: /chrome|edge|firefox|whale|brave/i.test(source.title || '') ? 'browser' : 'app',
  }
  const accepted = await invoke('desktop_set_permitted_targets', { targets: [target] }).catch(() => [])
  if (!accepted.length) {
    toast('영상 공유 중인 창과 다른 작업 창을 선택해 주세요.')
    return
  }
  state.desktopWork = {
    target: accepted[0],
    busy: false,
    lastSnapshot: null,
    timer: setInterval(() => { void pollDesktopWorkTick() }, 1800),
  }
  pushFeed('cut', `허용된 작업 창 관찰 시작 (UIA) · ${accepted[0].title}`)
  updateStatusUi()
  void pollDesktopWorkTick()
  toast(`작업 창 관찰 허용 · ${accepted[0].title.slice(0, 36)}`)
}

async function stopDesktopWorkObserver() {
  const dw = state.desktopWork
  if (!dw) return
  clearInterval(dw.timer)
  state.desktopWork = null
  episode.ingestDesktopSnapshot(null, Date.now())
  episode.policy.reset()
  await invoke('desktop_set_permitted_targets', { targets: [] }).catch(() => {})
  updateStatusUi()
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

async function setWindowLive(share,enabled) {
  if (!share || state.share!==share || state.extBridge?.connected || share.changingMode) return
  share.changingMode=true
  share.mode++
  try {
    await invoke('agent_cancel',{requestId:null,reset:true})
    if (state.share!==share) return
    await invoke('set_window_live',{window:share.window,pid:share.pid,enabled})
  } finally { share.changingMode=false }
  if (state.share!==share) return
  share.live=enabled
  share.useElapsed=enabled || !share.clock.hasTimeline
  share.lastPreviewSeq=0
  state.lastVisualTick=null
  if (episode.current) {
    episode.current.isLive=enabled
    episode.current.durationMs=share.useElapsed ? 0 : share.clock.duration
    episode.current.positionMs=share.useElapsed ? share.clock.tick(share.clock.playing) : share.clock.position
    episode.notePlaybackJump(episode.playbackGen+1)
  }
  $('#live-preview-img').hidden=true
  $('#preview-placeholder').hidden=false
  pushFeed('cut',enabled?'창 라이브 · 실시간 화면 입력 시작':'창 · 연속 화면 입력 중단')
  updateStatusUi()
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
  await invoke('desktop_set_video_window', { window: source.window }).catch(() => {})
  await invoke('bind_window_source', {
    window: source.window,
    pid: source.pid,
  }).catch(err => toast('공유 창 연결 실패: ' + String(err).slice(0, 80)))

  episode.syncMedia({ title: source.title, playbackStatus: 'playing' }, Date.now())
  state.share = {
    token,
    live:false, mode:0, changingMode:false, useElapsed:true, clock:new WindowClock(), mediaId:'', mediaTitle:'',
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
  state.share.clock.tick(true)
  if (source.live) {
    try { await setWindowLive(state.share,true) }
    catch (e) { toast('라이브 시작 실패 · ' + String(e)); updateStatusUi(); return }
  }
  else pushFeed('cut', `창 정보 · 원본은 요청할 때만 확인 · ${source.title}`)
  updateStatusUi()
  setTimeout(() => { void runSensingTick({ forceOs: true }) }, 260)
  if (!state.connected) void ensureLocalModel()
  toast(`공유 시작 · ${source.title.slice(0, 38)}`)
}

async function stopWindowShare({ keepVisualReset = true } = {}) {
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

    await invoke('agent_cancel',{requestId:null, reset:true}).catch(()=>{})
  await invoke('v2_stop_visual_stream').catch(() => {})
  await invoke('desktop_set_video_window', { window: null }).catch(() => {})
  await invoke('stop_app_audio', { token: share.token }).catch(() => {})
  if (keepVisualReset) {
    await invoke('v2_reset_visual_sensing').catch(() => {})
  }
  updateStatusUi()
}

// A missing local original can be re-opened only by the viewer. Scope the
// attachment as closely as the source, including after a playback jump.
function offerFrameReview(body, fin, scope) {
  const m=episode.current, target=fin?.reviewAtMs
  if (!m?.shareId || !state.extBridge || isRemoteEndpoint() || m.isLive ||
      !Number.isSafeInteger(target) || target<(m.visibleFrom||0) || target>m.positionMs) return
  const {shareId,videoId,frameEpoch,connectionSeq}=m
  const current=()=>!isRemoteEndpoint() && state.extBridge?.ready && !state.extBridge.isAd &&
    episode.current===m && !m.isLive && m.shareId===shareId && m.videoId===videoId &&
    m.frameEpoch===frameEpoch && m.connectionSeq===connectionSeq &&
    scope.episode===m.episodeId && scope.generation===episode.playbackGen &&
    target>=(m.visibleFrom||0) && target<=m.positionMs
  const review=document.createElement('button')
  review.type='button'
  review.className='chip'
  review.textContent=formatClock(target)+' 원본 확인 후 재생 위치 복원'
  review.onclick=async()=>{
    if (!current() || state.busy) return toast('공유 상태와 재생 위치를 확인해 주세요.')
    if (!window.confirm('공유 중인 영상의 재생을 잠시 멈추고 '+formatClock(target)+' 화면 한 장을 확인한 뒤 원래 위치로 돌아갑니다. 계속할까요?')) return
    if (!current() || state.busy) return
    review.disabled=true
    try {
      const frame=await invoke('revisit_video_frame',{videoId,connectionSeq,shareId,frameEpoch,
        positionMs:target,observedFromMs:m.visibleFrom||0})
      if (!current() || !body.isConnected || !frame?.image?.startsWith('data:image/jpeg;')) return
      const preview=document.createElement('img')
      preview.alt='재확인한 원본 '+formatClock(frame.positionMs)
      preview.style.maxWidth='100%'
      preview.src=frame.image
      const attach=document.createElement('button')
      attach.type='button'
      attach.className='chip'
      attach.textContent=formatClock(frame.positionMs)+' 원본을 다음 질문에 첨부'
      attach.onclick=()=>{
        if (state.busy || state.attachment || !current()) return toast('첨부 상태와 공유 영상을 확인해 주세요.')
        state.attachment={name:preview.alt,image:frame.image,valid:current}
        $('#attachment-label').textContent='첨부 · '+preview.alt
        $('#attachment-chip').hidden=false
      }
      review.replaceWith(preview,attach)
    } catch (error) {
      review.disabled=false
      toast(String(error)==='restore_failed'?'영상 재생 위치를 복원하지 못했습니다. 플레이어를 확인해 주세요.':'원본을 확인하지 못했습니다. '+String(error).slice(0,90))
    }
  }
  body.append(review)
}

async function submitChat(overrideText = null,automated=false) {
  if(state.switching)return
  if(state.extBridge?.playerReady===false){toast('브리지가 연결됐지만 영상 입력을 기다리고 있습니다.');return}
  if(state.extBridge&&(!state.extBridge.ready||!state.extBridge.watchable||state.extBridge.isAd)){toast('영상 전환 또는 광고가 끝날 때까지 기다려 주세요.');return}
  const input = $('#draft')
  const text = String(overrideText ?? input?.value ?? '').trim()
  if (!text) return
  if (!state.connected) {
    toast('로컬 모델 서버가 아직 준비 중입니다.')
    void ensureLocalModel()
    return
  }

  if (state.attachment?.valid && !state.attachment.valid()) {
    state.attachment=null
    $('#attachment-chip').hidden=true
    $('#attachment-label').textContent=''
    toast('공유 범위가 바뀌어 이전 원본 첨부를 취소했습니다.')
    return
  }
  stopSpeech()
  // Barge-in #1: If AI is still streaming a previous reply (or proactive check), abort it IMMEDIATELY and take the new question!
  if (state.busy && state.requestId) {
    await invoke('agent_cancel', { requestId: state.requestId, reset:false }).catch(() => {})
  } else if (!canUseConcurrentObserve()) {
    await invoke('agent_cancel',{requestId:null,reset:false}).catch(() => {})
  }

  if (overrideText === null && input) {
    input.value = ''
    autoResizeDraft()
  }
  const extraImage = state.attachment?.image || null
  state.attachment = null
  if ($('#attachment-label')) $('#attachment-label').textContent = ''
  if ($('#attachment-chip')) $('#attachment-chip').hidden = true

  const reqId = crypto.randomUUID()
  state.busy = true
  state.requestId = reqId
  state.domFirstAt=null
  state.lastFinishedMeta = null
  updateStatusUi()

  const origin=automated?'study':'chat'
  state.messages.push({role:'user',content:text,turnId:reqId,origin,at:Date.now()})
  void persistHistory()
  addMessageNode('user', text)
  const { bubble, body } = addMessageNode('assistant', '', { streaming: true })

  if(state.extBridge)episode.refreshClock()
  const turn = episode.prepareRuntimeTurn(text, state.messages.slice(state.toneFloorIndex, -1))
  turn.scope.askedAtMs=state.messages.at(-1).at

  const startedAt = performance.now()
  try {
    await memoryWrites
    const res = await invoke('agent_reply', {
      requestId:reqId, scope:turn.scope, history:turn.history, platform:turn.platform,
      work:turn.work, text:turn.cleanUserUtterance, attachment:extraImage,
      audioToken:state.share?.audioActive ? state.share.token : null,
    })
    state.lastFinishedMeta = res
    if (state.requestId !== reqId) return
    if (turn.scope.episode !== episode.runtimeScope().episode || turn.scope.generation !== episode.playbackGen) throw Error('__ABORTED__')
    delete bubble.dataset.waiting
    const replyText = typeof res === 'string' ? res : res?.reply
    const fin = (res && typeof res === 'object') ? res : state.lastFinishedMeta
    const finalText = String(replyText || bubble.textContent || '').trim() || '응답을 받지 못했습니다.'
    bubble.textContent = finalText
    if(res&&typeof res==='object')res.domFirstMs=Math.round((state.domFirstAt??performance.now())-startedAt)
    const ms = Math.round(performance.now() - startedAt)
    const kvNote = Number.isFinite(fin?.promptCachedTokens) && fin.promptCachedTokens > 0
      ? ` · KV ${fin.promptCachedTokens}`
      : ''
    state.lastLatencyLabel = `${(ms / 1000).toFixed(1)}s${kvNote}`
    const visParts = []
    if (extraImage) {
      visParts.push('첨부 이미지')
    } else if (fin?.attachedCount > 0) {
      visParts.push(`도구 화면 ${fin.attachedCount}컷`)
    } else if (String(fin?.evidenceStatus || '').startsWith('not_found')) {
      visParts.push('과거 화면 근거 없음')
    }
    if (fin?.attachedAudio) {
      visParts.push(`원음 ${(fin.audioDurationMs / 1000).toFixed(1)}초`)
    }
    visParts.push(describeTools(fin))
    if (fin.verification) {
      const label={not_checked:'미조회',linked:'근거 연결',partial:'부분 확인',failed:'조회 실패',
        image_unavailable:'원본 없음',empty:'일치 없음',insufficient:'근거 불충분',protocol_error:'응답 형식 오류',outside_session:'이번 관찰 이전'}
      visParts.push((label[fin.verification.status]||'근거 미확인')+' '+(fin.verification.used?.length||0)+'건')
      if(fin.reviewed)visParts.push('보완 조회')
    }
    // Keep the image reference and explicitly mark the model's interpretation.
    episode.rememberInspection(fin?.toolSteps, finalText)
    const receipts=[]
    if (Array.isArray(fin?.toolSteps) && fin.toolSteps.length) {
      for (const [index,st] of fin.toolSteps.entries()) {
        const receipt=episode.recordToolOutcome({
          turnId:reqId, callId:reqId+'.'+index, outcome:st.outcome||toolOutcome(st),
          evidence:(st.references||[]).filter(item=>item.kind!=='audience').map(item=>item.id).filter(Boolean),
          goal: text,
          tool: st.tool,
          reason: 'agent_tool_call',
          args: st.args,
          // Preserve the receipt even when the payload contains private text.
          // The original evidence remains in its scoped store.
          result: (st.outcome||toolOutcome(st))+' · '+(st.references?.length||0)+'건',
          error: st.executed===false?'실행 거절':st.error?'조회 오류':st.found===false?'결과 없음':null,
          wallMs: Date.now(),
        })
        if(receipt?.eventId)receipts.push(receipt)
      }
    }
    if (Number.isFinite(fin?.promptCachedTokens) && fin.promptCachedTokens > 0) {
      visParts.push(`KV ${fin.promptCachedTokens}`)
    }
    if (fin?.inputMode) visParts.push(fin.inputMode)
    const visLabel = visParts.length ? ` · ${visParts.join(' + ')}` : ' · 텍스트 대화'
    const meta = document.createElement('span')
    meta.className = 'msg-meta'
    meta.textContent = `${displayModel()} · ${ms}ms${visLabel}`
    body.append(meta)
    offerFrameReview(body,fin,turn.scope)

    // Only a validated proposal can create an approval card. Text itself has no authority.
    const actionCandidate = fin?.proposedAction
      ? {
          kind: fin.proposedAction.kind,
          targetHwnd: fin.proposedAction.targetHwnd,
          targetTitle: fin.proposedAction.targetTitle,
          label: fin.proposedAction.label,
          args: { controlId: fin.proposedAction.controlId || null },
        }
      : null
    if (actionCandidate) {
      renderActionApprovalCard(body, actionCandidate)
    }

    if (hasActiveVideoSource() || state.desktopWork) {
      episode.commitTurn(turn.cleanUserUtterance, finalText, {
        isProactive: false,
        newestFrameMs: fin?.newestFrameMs || 0,
        newestAudioMs: fin?.newestAudioMs || 0,
        mediaId: fin?.mediaId || null,
        nowMs: Date.now(),
      })
    }
    const saved=await Promise.all(receipts.map(r=>r.written))
    const receiptIds=receipts.filter((r,i)=>saved[i]===true).map(r=>r.eventId)
    if (state.requestId!==reqId) return
    const missing=(fin.toolSteps?.length||0)-receiptIds.length
    if(missing>0)meta.textContent+=' · 도구 기록 미저장 '+missing+'건'
    const detail=JSON.stringify({도구기록누락:missing,회차:fin.run||'일반',관찰순번:fin.readSeq,조회범위ms:fin.range,승인기억수:fin.notesUsed,
      근거확인:fin.verification,재확인실행:fin.reviewed,
      첫선택:fin.toolSteps?.[0]?.tool||fin.plan||'직접 응대',추론횟수:fin.passes,첫표시ms:fin.domFirstMs,사용토큰:fin.promptTokens,처리시간ms:ms,
      도구:(fin.toolSteps||[]).map(s=>({이름:s.tool,조건:s.args,실행:s.executed!==false,상태:s.outcome||toolOutcome(s),성공:(s.outcome||toolOutcome(s))==='returned',
        근거:(s.references||[]).map(r=>r.kind==='audience'?'임시 채팅':r.id),결과:s.status||s.outcome||toolOutcome(s)}))})
    state.messages.push({role:'assistant',content:finalText,origin,detail,turnId:reqId,refs:receiptIds})
    speakText(finalText)
    const latestUser=state.messages.findLast(m=>m.role==='user')
    void persistHistory().then(()=>{if(!automated&&latestUser?.id)library.suggest(latestUser.id)})
    return fin
  } catch (err) {
    delete bubble.dataset.waiting
    const msg = String(err)
    if (study && automated) reportStudy({stage:'reply_error',requestId:reqId,run:turn.scope.episode,elapsedMs:Math.round(performance.now()-startedAt),aborted:msg.includes('__ABORTED__')||state.requestId!==reqId})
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
        bubble.textContent = '(답변 중단됨)'
        bubble.style.color = 'var(--muted)'
      }
      return
    }
    bubble.textContent = `오류: ${msg}`
    bubble.style.color = 'var(--danger)'
  } finally {
    if (state.requestId === reqId) {
      state.busy = false
      state.requestId = null
      state.pendingBubble = null
      updateStatusUi()
    }
  }
}

function renderActionApprovalCard(parentBody, candidate) {
  const card = document.createElement('div')
  card.className = 'action-approval-card'
  card.innerHTML =
    `<div class="action-approval-head">실행 승인 요청 · ${escapeHtml(candidate.label)}</div>` +
    `<div class="action-approval-detail">도구: ${escapeHtml(candidate.kind)} · 대상 창: ${escapeHtml(candidate.targetTitle)} (승인 전 자동 실행 안 함)</div>` +
    '<div class="action-approval-btns">' +
    '<button type="button" class="btn primary" data-approve="yes">승인 후 실행</button>' +
    '<button type="button" class="btn" data-approve="no">취소</button>' +
    '</div>'
  const approveBtn = card.querySelector('[data-approve="yes"]')
  const cancelBtn = card.querySelector('[data-approve="no"]')
  cancelBtn?.addEventListener('click', () => {
    card.innerHTML = '<div class="action-approval-detail">실행을 취소했습니다.</div>'
  })
  approveBtn?.addEventListener('click', () => {
    void executeApprovedAction(candidate, card)
  })
  parentBody.append(card)
  scheduleScrollToBottom(false)
}

async function executeApprovedAction(candidate, card) {
  card.innerHTML = `<div class="action-approval-detail">승인됨 · '${escapeHtml(candidate.label)}' 실행 및 결과 검증 중…</div>`
  try {
    const pending = await invoke('action_request_approval', {
      kind: candidate.kind,
      targetHwnd: candidate.targetHwnd,
      controlId: candidate.args?.controlId || null,
      textArg: candidate.args?.textArg || null,
    })
    const verify = await invoke('action_execute_approved', {
      approvalToken: pending.approvalToken,
      kind: candidate.kind,
      targetHwnd: candidate.targetHwnd,
    })
    const statusText = verify.errorResolved
      ? '검증 완료 · 오류 해소됨'
      : (verify.remainingErrors?.length ? `검증 완료 · 남은 오류 ${verify.remainingErrors.length}건` : '검증 완료 · 상태 변화 확인')
    card.innerHTML =
      `<div class="action-approval-head"><span class="verified-badge${verify.remainingErrors?.length ? ' warn' : ''}">${escapeHtml(statusText)}</span></div>` +
      `<div class="action-approval-detail">${escapeHtml(verify.detail)}</div>`

    const summaryPrompt =
      `[승인된 작업 실행 검증]\n` +
      `- 실행 내용: ${verify.detail}\n` +
      `- 실행 전 URL: ${verify.beforeUrl || '(없음)'} | 오류: ${verify.beforeErrors?.join(' / ') || '없음'}\n` +
      `- 실행 후 URL: ${verify.afterUrl || '(없음)'} | 남은 오류: ${verify.remainingErrors?.join(' / ') || '없음'}\n` +
      `- 해소된 오류: ${verify.resolvedErrors?.join(' / ') || '없음'}\n` +
      `위 검증 결과를 바탕으로 사용자에게 현재 작업 창 상태를 솔직하고 간결하게 보고해라.`

    const reportText = await invoke('v2_action_verify_explain', {
      requestId: crypto.randomUUID(),
      targetHwnd: candidate.targetHwnd,
      summaryPrompt,
      afterFrameDataUrl: verify.afterFrameDataUrl || null,
    }).catch(() => `${verify.detail} (${statusText})`)

    addMessageNode('assistant', reportText, { meta: statusText })
    state.messages.push({ role: 'assistant', content: reportText })
    void pollDesktopWorkTick()
    void persistHistory()
  } catch (err) {
    card.innerHTML = `<div class="action-approval-detail" style="color:var(--danger)">실행 거부/실패: ${escapeHtml(String(err))}</div>`
  }
}

async function openWorkModal() {
  lastFocus = document.activeElement
  const sources = await invoke('audio_sources').catch(() => [])
  const videoWin = state.share?.window || 0
  const filtered = sources.filter(s => s.window !== videoWin)
  const currentHwnd = state.desktopWork?.target?.hwnd || 0
  const rows = filtered.length
    ? filtered.map(s =>
        `<label class="source-row"><input type="radio" name="work-win" value="${s.window}:${s.pid}" data-window="${s.window}" data-pid="${s.pid}" data-title="${escapeHtml(s.title)}"${s.window === currentHwnd ? ' checked' : ''}><span>${escapeHtml(s.title)}</span></label>`
      ).join('')
    : '<p class="hint">허용할 수 있는 다른 창이 없습니다. 브라우저나 작업 앱을 열어 두세요.</p>'
  $('#overlay').innerHTML =
    '<div class="backdrop"><section class="modal-card" role="dialog" aria-label="허용된 작업 창 설정">' +
    '<header class="modal-head"><strong>허용된 작업 창 선택 (Desktop Observer · UIA)</strong><button class="close-btn" data-action="close">×</button></header>' +
    `<div class="modal-body"><p class="hint">영상 관찰 창과 분리되어, 여기에서 허용한 브라우저·앱 창의 실제 오류만 감지하고 요청·승인 시에만 점검/조작합니다.</p>${rows}</div>` +
    '<div class="modal-actions">' +
    (currentHwnd ? '<button class="btn danger" data-action="stop-work">작업 관찰 해제</button>' : '') +
    '<button class="btn" data-action="refresh-work">새로고침</button>' +
    '<button class="btn primary" data-action="confirm-work">작업 창 허용</button>' +
    '</div></section></div>'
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
    `<div class="modal-body"><p class="hint">일반 창은 요청할 때만 화면을 확인합니다. 생방송을 연속으로 보려면 아래 옵션을 켜세요. 확장에서는 자동 감지나 직접 선택한 입력 방식을 사용합니다.</p><label class="checkline"><input type="checkbox" id="share-as-live">이 창의 생방송 화면을 연속 관찰</label>${rows}</div>` +
    '<div class="modal-actions"><button class="btn" data-action="refresh-share">새로고침</button><button class="btn primary" data-action="confirm-share">공유 시작</button></div>' +
    '</section></div>'
}

function renderPersonaPreviewHtml(persona) {
  if (!persona) {
    return '<span class="hint">페르소나 정보를 불러올 수 없습니다.</span>'
  }
  const toneTag = persona.tone === 'polite' ? '해요체' : '반말'
  const originTag = persona.isBuiltin ? '기본 프리셋' : '커스텀 JSON'
  const orTemp = Number(persona.observeReactTemperature ?? 0.62).toFixed(2)
  const chTemp = Number(persona.chatterTemperature ?? 0.72).toFixed(2)
  const chatTemp = Number(persona.chatTemperature ?? 0.35).toFixed(2)
  return (
    `<div class="persona-preview-top"><strong>${escapeHtml(persona.name || 'AIRI')}</strong>` +
    `<div class="preset-tags"><span class="tag">${toneTag}</span><span class="tag">${originTag}</span>` +
    `<span class="tag">T: 반응 ${orTemp} · 수다 ${chTemp} · 대화 ${chatTemp}</span></div></div>` +
    `<p class="hint">${escapeHtml(persona.description || '')}</p>` +
    `<p class="hint">외부 설정 경로: <code>%APPDATA%\\com.local.airi-companion\\personas\\${escapeHtml(persona.id)}.json</code> (Hard Boundary: beat·도구·보안 규칙은 항상 유지)</p>`
  )
}

async function openSettingsModal() {
  lastFocus = document.activeElement
  const [presets, personas, bridgeStatus, bridgeToken] = await Promise.all([
    invoke('discover_local_models').catch(() => []),
    invoke('list_personas').catch(() => []),
    invoke('ws_ingest_status').catch(() => null),
    invoke('get_bridge_token').catch(() => ''),
  ])
  state.presets = presets
  state.bridgeStatus = bridgeStatus
  state.bridgeToken = bridgeToken || ''
  state.personas = personas.length
    ? personas
    : [
        {
          id: 'friend-casual',
          name: 'AIRI',
          label: '편한 친구 (반말 · 기본)',
          description: '옆자리에서 같은 화면을 보며 자연스럽게 맞장구치고 돕는 편한 친구 톤.',
          tone: 'casual',
          observeReactTemperature: 0.62,
          chatterTemperature: 0.72,
          chatTemperature: 0.35,
          isBuiltin: true,
        },
        {
          id: 'analyst-polite',
          name: 'AIRI',
          label: '차분한 분석가 (해요체)',
          description: '과장 없이 핵심 포인트와 인과관계를 차분하게 짚어 주는 해요체 파트너.',
          tone: 'polite',
          observeReactTemperature: 0.45,
          chatterTemperature: 0.55,
          chatTemperature: 0.25,
          isBuiltin: true,
        },
        {
          id: 'streamer-hype',
          name: 'AIRI',
          label: '방송 메이트 (하이텐션 반말)',
          description: '결정적 순간에 에너지 넘치게 호응하고 유쾌하게 맞장구치는 라이브 코워칭 메이트.',
          tone: 'casual',
          observeReactTemperature: 0.75,
          chatterTemperature: 0.85,
          chatTemperature: 0.45,
          isBuiltin: true,
        },
      ]
  const s = state.settings
  const activePersonaId = s.personaId || (s.companionTone === 'polite' ? 'analyst-polite' : 'friend-casual')
  const activePersona = state.personas.find(p => p.id === activePersonaId) || state.personas[0]
  const personaOptions = state.personas.map(p => {
    const selected = p.id === activePersona?.id ? ' selected' : ''
    const suffix = p.isBuiltin ? '' : ' [커스텀]'
    return `<option value="${escapeHtml(p.id)}"${selected}>${escapeHtml(p.label || p.id)}${suffix}</option>`
  }).join('')
  const presetCards = state.presets.map(p => {
    const selected = p.modelPath === s.model && (!p.baseUrl || p.baseUrl === s.baseUrl)
    const tags = [
      p.isRemote
        ? '<span class="tag">프론티어 API</span>'
        : `<span class="tag">로컬 VRAM ~${(p.vramMib / 1024).toFixed(1)}GB</span>`,
      p.supportsVision ? '<span class="tag">비전</span>' : '',
      p.isRemote ? '<span class="tag">도구 호출</span>' : (p.kvCacheVerified ? '<span class="tag">KV캐시</span>' : '<span class="tag warn">KV 미지원</span>'),
    ].filter(Boolean).join('')
    return (
      `<button type="button" class="preset-card${selected ? ' selected' : ''}" data-preset-id="${escapeHtml(p.id)}">` +
      `<div class="preset-top"><strong>${escapeHtml(p.label)}</strong><div class="preset-tags">${tags}</div></div>` +
      `<span class="hint">${escapeHtml(p.note)}</span>` +
      '</button>'
    )
  }).join('')

  $('#overlay').innerHTML =
    '<div class="backdrop"><section class="modal-card" role="dialog" aria-label="프론티어 API 및 모델 설정">' +
    '<header class="modal-head"><strong>프론티어 API · 로컬 모델 설정</strong><button class="close-btn" data-action="close">×</button></header>' +
    '<div class="modal-body">' +
    '<div class="field"><span>프론티어 API 및 로컬 모델 프리셋 (클릭 시 주소·모델 자동 입력)</span>' +
    `<div class="preset-list">${presetCards || '<p class="hint">탐색된 프리셋이 없습니다.</p>'}</div></div>` +
    `<label class="field">API 엔드포인트 주소 (HTTPS 프론티어 또는 로컬 http://127.0.0.1:9931/v1)<input id="set-url" value="${escapeHtml(s.baseUrl)}" spellcheck="false"></label>` +
    `<label class="field">API 키 (프론티어 모델용 Bearer 키 · 로컬 서버는 비워둠)<input id="set-api-key" type="password" autocomplete="off" placeholder="AIza... / sk-... / sk-or-..." value="${escapeHtml(s.apiKey || '')}" spellcheck="false"></label>` +
    `<label class="field">모델 ID 또는 로컬 GGUF 경로<input id="set-model" value="${escapeHtml(s.model)}" spellcheck="false"></label>` +
    `<label class="field">mmproj GGUF 경로 (로컬 비전 모델용 · 원격 API는 비워둠)<input id="set-mmproj" value="${escapeHtml(s.mmprojPath || '')}" spellcheck="false"></label>` +
    `<label class="field">LoRA 경로 (선택)<input id="set-lora" value="${escapeHtml(s.loraPath || '')}" spellcheck="false"></label>` +
    `<label class="field">llama-server.exe 경로 (로컬 실행 시)<input id="set-exe" value="${escapeHtml(s.serverExecutable)}" spellcheck="false"></label>` +
    `<div class="field"><label for="set-persona">페르소나 (캐릭터 인격 · 5-Layer)</label>` +
    `<select id="set-persona">${personaOptions}</select>` +
    `<div id="persona-preview" class="persona-preview">${renderPersonaPreviewHtml(activePersona)}</div></div>` +
    `<div class="field"><span>브라우저 확장 브리지 (ws://127.0.0.1:9935 · 상호 배타 입력)</span>` +
    `<div class="persona-preview">` +
    `<div class="persona-preview-top"><strong>${state.bridgeStatus?.connected ? '확장 연결됨 · OS 창 캡처 꺼짐' : (state.bridgeStatus?.running ? '로컬 WS 서버 대기 중 (9935)' : 'WS 대기')}</strong>` +
    `<div class="preset-tags"><button type="button" class="btn" data-action="copy-bridge-token">토큰 복사</button><button type="button" class="btn" data-action="rotate-bridge-token">토큰 재발급</button></div></div>` +
    `<p class="hint">Chrome/Edge에서 <code>airi-companion/extension</code> 폴더를 압축해제 로드한 뒤 위 토큰을 1회 붙여넣으세요. 영상 탭에서 현재 탭 함께 보기를 누르세요. 무자막 라이브의 소리 전사는 별도 허용이 필요합니다.</p>` +
    `</div></div>` +
    `<label class="field">무자막 라이브 ASR 폴백 (확장 모드에서 10초 이상 자막 없을 때만 동작)` +
    `<select id="set-asr-fallback">` +
    `<option value="cloud"${(s.asrFallbackMode || 'cloud') === 'cloud' ? ' selected' : ''}>클라우드 전사 gpt-4o-mini-transcribe (권장 · 로컬 RAM 0MB)</option>` +
    `<option value="local_lazy"${s.asrFallbackMode === 'local_lazy' ? ' selected' : ''}>로컬 Whisper 지연 로드 (필요 시 로드 · 유휴 자동 해제)</option>` +
    `<option value="off"${s.asrFallbackMode === 'off' ? ' selected' : ''}>사용 안 함 (자막·화면만 사용)</option>` +
    `</select></label>` +
    `<label class="checkline"><input type="checkbox" id="set-beat-observer"${s.beatObserverEnabled !== false ? ' checked' : ''}>관찰 켜기 (라이브 화면 · 일반 영상의 플랫폼 정보)</label>` +
    `<label class="checkline"><input type="checkbox" id="set-proactive"${s.proactiveEnabled ? ' checked' : ''}>허용된 작업 창 오류 1회 도움 제안 켜기 (기본 침묵 정책)</label>` +
    `<label class="checkline"><input type="checkbox" id="set-video-chatter"${s.videoChatterEnabled ? ' checked' : ''}>영상 같이 보기 수다 모드 켜기 (선택 · 기본 OFF)</label>` +
    `<label class="checkline"><input type="checkbox" id="set-audit-replay"${s.auditReplayEnabled ? ' checked' : ''}>이미지 진단 시 리플레이 번들 저장 (일반 대화는 성능 수치만 기록)</label>` +
    `<label class="checkline"><input type="checkbox" id="set-voice"${s.voiceEnabled ? ' checked' : ''}>로컬 한국어 TTS 음성 출력 켜기</label>` +
    `<label class="field">고정 사용자 메모 (최대 5줄)<textarea id="set-profile" rows="3">${escapeHtml((s.userProfile || []).join('\n'))}</textarea></label>` +
    '</div>' +
    '<div class="modal-actions">' +
    '<button class="btn" data-lib="messages" data-action="clear-chat">대화 기록 관리</button>' +
    '<button class="btn" data-action="restart-server">재연결 / 재시작</button>' +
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
      if ($('#set-url') && p.baseUrl) $('#set-url').value = p.baseUrl
      if ($('#set-model')) $('#set-model').value = p.modelPath
      if ($('#set-mmproj')) $('#set-mmproj').value = p.mmprojPath || ''
      if ($('#set-lora')) $('#set-lora').value = p.loraPath || ''
      document.querySelectorAll('.preset-card').forEach(c => c.classList.toggle('selected', c === presetBtn))
      if (p.isRemote && !($('#set-api-key')?.value || '').trim()) {
        $('#set-api-key')?.focus()
        toast(`프리셋 선택: ${p.label} — API 키를 입력한 뒤 '저장 및 적용'을 누르세요.`)
      } else {
        toast(`프리셋 선택: ${p.label} — '저장 및 적용'을 누르면 전환됩니다.`)
      }
    }
    return
  }

  const quickBtn = e.target.closest('.quick-chip')
  if (quickBtn) {
    const prompt = quickBtn.dataset.quickPrompt
    if (prompt) void submitChat(prompt)
    return
  }

  const btn = e.target.closest('button')
  if (!btn) return

  if (btn.id === 'settings-button') { void openSettingsModal(); return }
  if (btn.id === 'connect-button') {
    if (isRemoteEndpoint() && !String(state.settings.apiKey || '').trim()) {
      void openSettingsModal()
    } else {
      void ensureLocalModel()
    }
    return
  }
  if (btn.id === 'memory-export-btn') {
    try {
      const outPath = await invoke('memory_export_markdown')
      toast(`기억 기록 내보내기 완료: ${String(outPath || '기록.md').slice(-48)}`)
    } catch (err) {
      toast('내보내기 실패: ' + String(err))
    }
    return
  }
  if (btn.id === 'quick-share' || btn.dataset.action === 'open-share') { void openShareModal(); return }
  if (btn.id === 'quick-work' || btn.dataset.action === 'open-work') { void openWorkModal(); return }
  if (btn.id === 'theme-toggle-btn') {
    applyTheme(state.theme === 'dark' ? 'light' : 'dark')
    return
  }
  if (btn.id === 'toggle-feed-btn') {
    state.feedCollapsed = !state.feedCollapsed
    $('#feed-drawer')?.classList.toggle('collapsed', state.feedCollapsed)
    btn.setAttribute('aria-expanded', String(!state.feedCollapsed))
    return
  }
  if (btn.id === 'scroll-bottom-btn') {
    state.userNearBottom = true
    scheduleScrollToBottom(true)
    return
  }
  if (btn.id === 'clear-attachment-btn') {
    state.attachment = null
    if ($('#attachment-label')) $('#attachment-label').textContent = ''
    if ($('#attachment-chip')) $('#attachment-chip').hidden = true
    return
  }
  if (btn.dataset.action === 'abort-chat') {
    stopSpeech()
    if (state.busy && state.requestId) {
      void invoke('agent_cancel', { requestId: state.requestId, reset:false }).catch(() => {})
    }
    return
  }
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
  if (btn.id === 'chatter-toggle-button') {
    state.settings.videoChatterEnabled = !state.settings.videoChatterEnabled
    await invoke('save_settings', { settings: state.settings }).catch(() => {})
    updateStatusUi()
    toast(state.settings.videoChatterEnabled ? '영상 같이 보기 먼저 말하기를 켰습니다.' : '영상 먼저 말하기를 껐습니다.')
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
  if (action === 'refresh-work') { await openWorkModal(); return }
  if (action === 'confirm-work') {
    const picked = document.querySelector('input[name="work-win"]:checked')
    if (!picked) { toast('허용할 작업 창을 선택해 주세요.'); return }
    const source = {
      window: Number(picked.dataset.window),
      pid: Number(picked.dataset.pid),
      title: picked.dataset.title || '',
    }
    closeOverlay()
    await startDesktopWorkObserver(source)
    return
  }
  if (action === 'stop-work') {
    closeOverlay()
    await stopDesktopWorkObserver()
    toast('작업 창 관찰을 해제했습니다.')
    return
  }
  if (action === 'inspect-work-now') {
    btn.closest('.action-approval-card')?.remove()
    void submitChat('작업 화면 오류 확인해 줘')
    return
  }
  if (action === 'dismiss-proposal') {
    const card = btn.closest('.action-approval-card')
    if (card) card.innerHTML = '<div class="action-approval-detail">이 오류 제안은 숨겼습니다. 동일 오류가 유지되는 동안 다시 묻지 않습니다.</div>'
    return
  }
  if (action === 'confirm-share') {
    const picked = document.querySelector('input[name="share-win"]:checked')
    if (!picked) { toast('공유할 창을 선택해 주세요.'); return }
    const source = {
      live: Boolean($('#share-as-live')?.checked),
      window: Number(picked.dataset.window),
      pid: Number(picked.dataset.pid),
      title: picked.dataset.title || '',
    }
    closeOverlay()
    await startWindowShare(source)
    return
  }
  if (action === 'toggle-window-live' && state.share) {
    try { await setWindowLive(state.share,!state.share.live) } catch (e) { toast(String(e)) }
    return
  }
  if (action === 'verify-image-pipeline') {
    void runVerifyImagePipeline()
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
      pushFeed('cut', '수동 영역 해제 → 전체 창 확인')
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
  if(action==='clear-chat'){closeOverlay();return}
  if (action === 'copy-bridge-token') {
    const tok = state.bridgeToken || await invoke('get_bridge_token').catch(() => '')
    if (tok) {
      state.bridgeToken = tok
      try {
        await navigator.clipboard.writeText(tok)
        toast('브라우저 확장 브리지 토큰을 클립보드에 복사했습니다.')
      } catch {
        toast('클립보드 복사에 실패했습니다.')
      }
    }
    return
  }
  if (action === 'rotate-bridge-token') {
    const fresh = await invoke('rotate_bridge_token').catch(() => '')
    if (fresh) {
      state.bridgeToken = fresh
      try { await navigator.clipboard.writeText(fresh) } catch {}
      toast('브리지 토큰을 새로 발급하고 클립보드에 복사했습니다. 확장에 새 토큰을 붙여넣어 주세요.')
    }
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
    const selectedPersonaId = ($('#set-persona')?.value || state.settings.personaId || 'friend-casual').trim()
    const selectedPersona = state.personas.find(p => p.id === selectedPersonaId)
    const next = {
      ...state.settings,
      model: $('#set-model').value.trim(),
      mmprojPath: $('#set-mmproj').value.trim(),
      loraPath: $('#set-lora').value.trim(),
      baseUrl: $('#set-url').value.trim().replace(/\/$/, ''),
      apiKey: ($('#set-api-key')?.value || '').trim(),
      serverExecutable: $('#set-exe').value.trim(),
      personaId: selectedPersonaId,
      companionTone: selectedPersona?.tone || state.settings.companionTone || 'casual',
      beatObserverEnabled: Boolean($('#set-beat-observer')?.checked),
      proactiveEnabled: $('#set-proactive').checked,
      videoChatterEnabled: Boolean($('#set-video-chatter')?.checked),
      auditReplayEnabled: Boolean($('#set-audit-replay')?.checked),
      asrFallbackMode: ($('#set-asr-fallback')?.value || state.settings.asrFallbackMode || 'cloud').trim(),
      voiceEnabled: $('#set-voice').checked,
      userProfile: ($('#set-profile').value || '').split(/\r?\n/).map(s => s.trim()).filter(Boolean).slice(0, 5),
    }
    try {
      const serverChanged =
        next.model !== state.settings.model ||
        next.mmprojPath !== state.settings.mmprojPath ||
        next.loraPath !== state.settings.loraPath ||
        next.baseUrl !== state.settings.baseUrl ||
        next.apiKey !== state.settings.apiKey ||
        next.serverExecutable !== state.settings.serverExecutable
      const personaChanged =
        next.personaId !== state.settings.personaId ||
        next.companionTone !== state.settings.companionTone
      state.settings = await invoke('save_settings', { settings: next })

      if (personaChanged) {
        // Clear old persona/tone momentum from dialogue history so switches take effect cleanly on the very next turn!
        episode.resetDialogueHistory()
        state.toneFloorIndex = state.messages.length
    await invoke('agent_cancel',{requestId:null, reset:true}).catch(()=>{})
      }
      closeOverlay()
      updateStatusUi()
      if (serverChanged) {
        toast(`모델 전환 중: ${displayModel(next.model)}`)
      } else if (personaChanged && selectedPersona) {
        toast(`페르소나 적용: ${selectedPersona.label || selectedPersona.id}`)
      } else {
        toast('설정을 저장했습니다.')
      }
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
  if (e.target.id === 'draft') {
    autoResizeDraft()
    if (e.target.value.trim()) {
      stopSpeech()
      if (state.proactiveBusy && !canUseConcurrentObserve()) {
        void invoke('agent_cancel',{requestId:null,reset:false}).catch(() => {})
      }
    }
  }
})

document.addEventListener('change', e => {
  if (e.target.id === 'set-persona') {
    const picked = state.personas.find(p => p.id === e.target.value)
    const preview = $('#persona-preview')
    if (preview && picked) {
      preview.innerHTML = renderPersonaPreviewHtml(picked)
    }
    return
  }
  if (e.target.id === 'file' && e.target.files?.[0]) {
    const file = e.target.files[0]
    const reader = new FileReader()
    reader.onload = () => {
      state.attachment = { name: file.name, image: String(reader.result || '') }
      if ($('#attachment-label')) $('#attachment-label').textContent = `첨부 · ${file.name}`
      if ($('#attachment-chip')) $('#attachment-chip').hidden = false
    }
    reader.readAsDataURL(file)
  }
})

document.addEventListener('keydown', e => {
  if ($('#library').open)return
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
      void invoke('agent_cancel', { requestId: state.requestId, reset:false }).catch(() => {})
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
  applyTheme(state.theme)
  $('#messages')?.addEventListener('scroll', () => {
    const box = $('#messages')
    if (!box) return
    const gap = box.scrollHeight - box.scrollTop - box.clientHeight
    state.userNearBottom = gap < 56
    const scrollBtn = $('#scroll-bottom-btn')
    if (scrollBtn) scrollBtn.hidden = state.userNearBottom
  }, { passive: true })

  if (!invoke || !listen) {
    renderAllMessages()
    renderFeed()
    updateStatusUi()
    return
  }
  await profilePhoto.load().catch(() => {})
  episode.ledger.setPersistenceHooks({
    // Captions and their supersession link are one native transaction.
    onEvent: ({captureMeta,...record}) => {
      return queueMemory('memory_append_event', { record, capture:captureMeta })
    },
    onStateCard: card => {
      queueMemory('memory_save_state_card', { card })
    },
  })
  await library.open()

  state.settings = await invoke('get_settings')
  if (await invoke('watch_study',{data:null})) {
    study = new WatchStudy(await invoke('watch_study',{data:{stage:'field_option'}}))
    reportStudy({stage:'ready'})
    toast('장기 관찰 모드 · Chrome 확장에서 영상 탭을 연결하면 시작합니다.')
  }

  renderFeed()

  await listen('agent-tool', ({ payload }) => {
    if (payload.requestId === state.requestId) pushFeed('cut', '도구 실행 · ' + payload.tool)
  })
  await listen('chat-delta', ({ payload }) => {
    if (payload.requestId !== state.requestId || !state.pendingBubble) return
    if (state.pendingBubble.dataset.waiting) {
      delete state.pendingBubble.dataset.waiting
    }
    state.domFirstAt??=performance.now()
    state.pendingBubble.append(document.createTextNode(payload.content))
    scheduleScrollToBottom(false)
  })
  await listen('chat-finished', ({ payload }) => {
    if (payload.requestId === state.requestId) {
      state.lastFinishedMeta = payload
    }
  })
  await listen('ws-ingest-status', ({ payload }) => {
    void handleWsIngestStatus(payload)
  })
  await listen('ws-ingest-media', ({ payload }) => {
    handleWsIngestMedia(payload)
  })
  await listen('ws-ingest-scene',({payload})=>{
    const ext=state.extBridge
    if(state.switching || !(ext?.isLive || ext?.adaptiveVod) || ext.isAd || !ext.watchable ||
        ext.connectionSeq!==payload?.connectionSeq || isRemoteEndpoint()) return
    if(episode.ingestScene(payload)) void scheduleObservation()
  })
  await listen('ws-ingest-frame-ready',()=>{
    if(state.extBridge?.isLive && !state.extBridge.isAd)void runExtensionBridgeTick()
  })
  await listen('ws-ingest-gap',({payload})=>{
    if(!episode.current)return
    pushFeed('check',payload)
    episode.ledger.appendEvent({source:'media',eventType:'gap',captureMeta:{axis:episode.current.isLive?'watch':'media',channel:'asr',reason:'unavailable'},appOrUrl:episode.storageKey(),
      mediaPositionMs:episode.current.positionMs,playbackGen:episode.playbackGen,summary:String(payload),status:'gap'})
  })
  await listen('ws-ingest-caption', ({ payload }) => {
    handleWsIngestCaption(payload)
  })
  await listen('ws-ingest-vod-index', ({ payload }) => {
    handleWsIngestVodIndex(payload)
  })
  const initialBridge = await invoke('ws_ingest_status').catch(() => null)
  if (initialBridge) {
    void handleWsIngestStatus(initialBridge)
  }

  updateStatusUi()
  void refreshDiagnostics()
  diagTimer = setInterval(() => { void refreshDiagnostics() }, 30000)
  void ensureLocalModel()
  if (import.meta.env.VITE_AIRI_BENCHMARK === '1') {
    const { exercise } = await import('./runtime-benchmark.mjs')
    await exercise({ invoke, state, episode, flush: () => memoryWrites })
  }
}

window.addEventListener('beforeunload', () => {
  if (diagTimer) clearInterval(diagTimer)
})

init().catch(err => toast(String(err)))
