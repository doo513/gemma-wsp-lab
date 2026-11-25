'use strict'

import { ScreenSharingSession, regionFromPreview, verifyScreenModels } from './screen-sharing.js'
import { AppSound } from './app-sound.js'
import { ProactiveDirector, videoNominationIssue } from './proactive-agent.mjs'
import { SceneTimeline, fitScreenRequest, formatScreenContext } from './scene-timeline.mjs'
import { ObservationCoverage } from './observation-coverage.mjs'
import { audioSample, commentExpiry, currentSample, freshForComment, mediaNow, questionFrames, LIVE_AUDIO_WINDOW_MS } from './media-time.mjs'
import { visualSequenceParts } from './visual-sequence.mjs'
import { createProactiveTrace } from './proactive-trace.mjs'
import { CaptionTrack, dialoguePart, mergeDialogue, parseCaptions, parseTime } from './dialogue.mjs'
import { SessionRecord, attachRecordedMemory, scopeArchiveQuestion } from './session-record.mjs'
import { ShareNotes, shareNotesContext } from './share-notes.mjs'
import { PersonalCompanion } from './personal-companion.mjs'
import { ConversationEvents, continuityContext, eventContext, groundedRecallDay, percentageBounds, recalledRecordParts, situationParts } from './conversation-events.mjs'
import { videoInput } from './live-video.mjs'

const $ = selector => document.querySelector(selector)
const invoke = window.__TAURI__?.core?.invoke
const listen = window.__TAURI__?.event?.listen
const systemAudioSource = Object.freeze({
  scope: 'system', window: 0, pid: 0, title: 'PC 전체 소리',
})

function audioSourceKey(source) {
  return source ? source.window + ':' + source.pid : ''
}

function selectedAudioSource() {
  if (state.audioSelection === 'system') return systemAudioSource
  const source = sound.sources.find(item => audioSourceKey(item) === state.audioSelection)
  return source ? { ...source, scope: 'app' } : null
}

const state = {
  settings: {
    baseUrl: 'http://127.0.0.1:9931/v1',
    model: 'unsloth/gemma-4-E4B-it-GGUF:Q4_K_M',
    serverExecutable: 'llama.exe',
    userProfile: [],
    voiceEnabled: false,
    companionTone: 'casual',
    proactiveEnabled: false,
    desktopAwareness: false,
  },
  messages: [],
  chatSessionId: null,
  shareNotes: [],
  events: null,
  sessionSwitching: false,
  connected: false,
  serverOwned: false,
  serverStarting: false,
  busy: false,
  requestId: null,
  availableModels: [],
  tab: 'roles',
  pendingAssistant: null,
  modelCapacity: null,
  unlisten: [],
  screenState: { status: 'stopped' },
  screenTestBusy: false,
  speaking: false,
  activeTool: '',
  mindStripHidden: false,
}
let lastFocus
let toastTimer
let captions = null
let captionLoad = 0
let director = new ProactiveDirector(mediaNow())
let desktopPollTimer = null
let sensoryPollTimer = null
// A user turn takes the output lane. The input lane keeps observing the share.
let perceiveRequestId = null
let perceptionModality = null
let observingAudio = null
let listeningRequestId = null
let decideRequestId = null
let decideKind = null // 'decide' | 'followup'
let sparkQueue = []
let decidingSpark = null
const beginTrace = createProactiveTrace(entry => invoke('append_proactive_trace', { entry }), mediaNow,
  error => { console.warn('먼저 말하기 진단 기록 저장 실패', error) })
let userActiveAt = 0
let timeline = null
let sceneTimer
let perceptionIssue = ''
let lastVisualReason = ''
let lastObservationWasVisual = false
let lastBoundary = 0
let sessionChatStart = 0
let lastSharedReply = null
let pendingAudio = []
let audioPull = null
let lastRoutedAudioEndMs = 0
let titleSwitchTimer = null
let nativeAudioSupported = true
let lastAudioEvidence = null
let lastDesktopSnapshot = null
let sparkSpeechTimer = null
let recording = null
let registeredShare = null
let shareRegistration = Promise.resolve()
const sessionDrafts = new Map()
let shareNoteRetryTimer = null
const shareNotes = new ShareNotes({
  clock: mediaNow,
  save: draft => {
    cancelDecision(null, 'archive_due')
    return invoke('write_share_note', { draft })
  },
  onSaved: (sessionId, note) => {
    if (sessionId === state.chatSessionId && !state.shareNotes.some(item =>
      item.shareId === note.shareId && item.from === note.from && item.until === note.until
    )) state.shareNotes.push(note)
  },
  onStatus: () => {
    renderScreenState()
    clearTimeout(shareNoteRetryTimer)
    if (shareNotes.retryAt > mediaNow() && state.connected) {
      shareNoteRetryTimer = setTimeout(checkShareNotes, shareNotes.retryAt - mediaNow() + 5)
    }
    if (!shareNotes.writing && $('#chat-session-list')) void chatSessionsPanel()
  },
})

function checkShareNotes() {
  shareNotes.collectDue(mediaNow())
  if (state.connected && !state.busy && !state.sessionSwitching) void shareNotes.flush()
}

let chatSave = Promise.resolve()
function saveSessionMessages(sessionId = state.chatSessionId, messages = state.messages) {
  const snapshot = messages.slice()
  const next = chatSave.then(() => invoke('save_session_messages', { sessionId, messages: snapshot }))
  chatSave = next.catch(() => {})
  return next
}

function personalContext() {
  const native = screenShare.windowSource
  return { sessionId: state.chatSessionId, shareId: screenShare.sessionToken || null,
    source: native ? native.pid + '/' + native.window : state.screenState.sourceName || '', audioToken: sound.token, now: mediaNow() }
}

function eventScope(shareId = screenShare.sessionToken) {
  return { shareId, source: screenShare.lastWindowTitle || state.screenState.sourceName || '공유 화면',
    scopeId: shareId && shareId === screenShare.sessionToken ? screenShare.liveVideo?.scopeId : undefined }
}

const personal = new PersonalCompanion({
  invoke, context: personalContext,
  occupied: () => state.sessionSwitching || state.busy || state.speaking || shareNotes.writing ||
    Boolean(decideRequestId || $('#draft')?.value.trim() ||
      (state.settings.voiceEnabled && (window.speechSynthesis?.speaking || window.speechSynthesis?.pending))),
  canVerify: item => {
    if (!canObserveShare() || state.sessionSwitching || shareNotes.writing || perceiveRequestId) return false
    if (state.busy) return state.modelCapacity?.slots >= 2 && Boolean(state.firstReplyAt)
      && (item.nominated || item.proof.at >= state.firstReplyAt)
    return !$('#draft')?.value.trim()
  },
  beforeDeliver: () => chatSave,
  present: message => {
    if (state.messages.some(m => m.id === message.id)) return
    state.messages.push(message)
    director.lastSpeakAt = mediaNow()
    decorateMessage(addMessage('assistant', message.content), message)
    $('#messages').scrollTop = $('#messages').scrollHeight
    speakReply(message.content)
  },
  issue: text => { perceptionIssue = '맡긴 알림 처리 대기 · ' + text.slice(0,150); updateMindStrip() },
})

const sound = new AppSound(invoke, () => {
  if (timeline) {
    const sample = sound.recent.at(-1)
    if (sample?.labels.length) timeline.observe(sample.at, 'sounds', { end: sample.at, text: sample.labels.join(', ') })
  }
  const status = $('#audio-status')
  if (status) {
    status.textContent = sound.status
  }
  if ($('#transcript-status')) $('#transcript-status').textContent = [sound.transcriptStatus, sound.lastTranscript].filter(Boolean).join(' · ')
  const toggle = $('#audio-toggle')
  if (toggle) {
    toggle.checked = Boolean(sound.token)
    toggle.disabled = !screenShare.stream || !selectedAudioSource()
  }
  if ($('#reply-audio-mode')) $('#reply-audio-mode').disabled = !sound.token || !sound.liveAudioEnabled
  if ($('#audio-source')) $('#audio-source').disabled = Boolean(sound.token)
  const language = $('#transcript-language')
  if (language) language.disabled = !sound.whisperEnabled || sound.starting || state.languageChanging
  renderScreenState()
  updateCompanionBadge()
})
async function useWhisperFallback(token) {
  if (!token || sound.token !== token || !screenShare.active) return
  nativeAudioSupported = false
  pendingAudio = pendingAudio.filter(item => !item.clip)
  timeline?.retireNativeAudio()
  if (await sound.enableTranscription(token) && sound.token === token) {
    toast('선택한 소리 대상을 유지한 채 Whisper 전사로 전환했습니다.')
  }
}
function queueAudio(item) {
  if (!screenShare.active || !sound.token || item.end <= item.start) return
  if (!item.complete && item.end < lastRoutedAudioEndMs + 400) return
  if (pendingAudio.some(old => old.source === item.source &&
      old.start <= item.start && old.end >= item.end && (old.complete || !item.complete))) return
  pendingAudio = pendingAudio.filter(old => old.source !== item.source ||
    old.start < item.start || old.end > item.end || (old.complete && !item.complete))
  pendingAudio.push({ ...item, scope: eventScope() })
  pendingAudio.sort((a, b) => a.end - b.end)
  pendingAudio = pendingAudio.slice(-4)
}

sound.onCompleted = lines => {
  for (const line of lines) {
    timeline?.observe(line.end, 'lines', line)
    if (line.text?.trim()) queueAudio({ start: line.start, end: line.end,
      complete: true, source: 'transcript', text: line.text })
  }
  if (lines.length) void runSilentPerception()
}
sound.onStopped = () => {
  personal.dropAudio()
  pendingAudio = []
  audioPull = null
  lastRoutedAudioEndMs = 0
  lastAudioEvidence = null
  cancelPerception('audio')
  cancelDecision(null, 'audio_stopped')
  clearSparkQueue('audio_stopped')
  director.onAudioShareStopped()
  timeline?.forgetAudio()
}
sound.onTranscriptionEnabled = () => {
  pendingAudio = pendingAudio.filter(item => !item.clip)
}
sound.onCompletedClip = clip => {
  if (!nativeAudioSupported || !sound.liveAudioEnabled || !clip.wavBase64) return
  queueAudio({ start: clip.startMs, end: clip.endMs, complete: true, source: 'audio-observation', clip })
  void runSilentPerception()
}
const screenShare = new ScreenSharingSession(invoke, screenState => {
  const statusChanged = state.screenState.status !== screenState.status
  state.screenState = screenState
  if (screenShare.stream && screenShare.sessionToken && registeredShare !== screenShare.sessionToken) {
    registeredShare = screenShare.sessionToken
    state.events?.startShare(registeredShare)
    setMediaSession(registeredShare, true)
  }
  if (screenShare.stream && screenShare.sessionToken && screenState.sourceName && screenState.status !== 'source-select' &&
    state.chatSessionId && !shareNotes.active) {
    shareNotes.start({
      sessionId: state.chatSessionId, shareId: screenShare.sessionToken,
      source: screenState.sourceName || '공유 화면', at: mediaNow(),
    })
  }
  if (statusChanged && screenState.status === 'source-select') {
    clearInterval(sceneTimer)
    timeline = new SceneTimeline((kind, observation) => shareNotes.observe(kind, observation), { groupOnly: true })
    lastSharedReply = null
    sessionChatStart = state.messages.length
    lastBoundary = 0
    lastVisualReason = ''
    lastObservationWasVisual = false
    state.audioSelection = ''
    lastAudioEvidence = null
    perceptionIssue = ''
    sceneTimer = setInterval(() => {
      for (const line of captions?.records(mediaNow()) || []) {
        if (line.complete) timeline?.observe(line.end, 'lines', line)
      }
      checkShareNotes()
    }, 1500)
  }
  if (screenState.status === 'stopped') clearInterval(sceneTimer)
  if (statusChanged && $('#screen-capture-status')) screenSharePanel()
  syncProactiveLoops()
  renderScreenState()
})
screenShare.memorySearchEnabled = Boolean(state.useScreenMemory)
screenShare.onVideoReady = () => { if (canObserveShare()) void runSilentPerception() }
screenShare.onCoverageScope = scope => state.coverage?.begin(scope)
screenShare.onCaptureSample = (id, at, available) => {
  if (available) state.coverage?.capture(id, at)
  else state.coverage?.unavailable(id, at)
}
screenShare.onVideoGap = (start, end, reason, id) => {
  timeline?.markVisualGap(start, end)
  if (reason === 'skipped') state.coverage?.skipped(id, end)
}
screenShare.onRegionChange = () => {
  cancelPerception('visual')
  cancelDecision(null, 'region_changed')
  clearSparkQueue('region_changed')
  lastVisualReason = ''
  state.events?.cut(screenShare.sessionToken, mediaNow())
}

function trackConfirmedPixels(events, shareId, sample, scopeId) {
  const span = events?.trackVisible(shareId, sample, scopeId)
  if (span?.scopeId) state.coverage?.identical(span.scopeId, span.from, span.through)
}

screenShare.onSample = sample => {
  trackConfirmedPixels(state.events, screenShare.sessionToken, sample, screenShare.liveVideo?.scopeId)
  if (screenShare.liveVideo && canObserveShare()) {
    screenShare.liveVideo.observer.offer(sample.frame, sample.at)
    if (screenShare.liveVideo.observer.pending) void runSilentPerception()
  }
}

screenShare.onSceneFrame = (previous, frame) => {
  if (!timeline) return
  const cut = previous && frame.changedPixels >= 0.35
  if (cut) {
    state.events?.cut(screenShare.sessionToken, frame.capturedAt)
    if (frame.capturedAt - lastBoundary >= 600) {
      timeline.split(frame.capturedAt)
      lastBoundary = frame.capturedAt
    }
  }

}
screenShare.onWindowTitleChange = (newTitle, oldTitle, at) => {
  // Real browser tab / YouTube video / app title transition on the shared window.
  sound.markSceneCut(at)
  cancelPerception()
  pendingAudio = []
  state.events?.cut(screenShare.sessionToken, at)
  cancelDecision(null, 'source_changed')
  clearSparkQueue('source_changed')
  const spark = director.onSharedWindowTitleChange(newTitle, oldTitle, at)
  updateMindStrip()
  if (canObserveShare()) {
    clearTimeout(titleSwitchTimer)
    titleSwitchTimer = setTimeout(async () => {
      await runSilentPerception({ catchUp: true })
      if (spark) enqueueSpark(spark)
    }, 2200)
  }
}
function setMediaSession(session, active) {
  const change = shareRegistration.then(() => invoke('set_media_session', { session, active }))
  shareRegistration = change.catch(() => {})
  return change
}

function finishRecording(record, snapshot, audioStopped) {
  state.recordingMessage = '기록 정리 중 · 공유 종료 시점까지 전사합니다.'
  void record.finish(snapshot, audioStopped).then(({ path, cleanupPending }) => {
    state.recordingMessage = cleanupPending ? '기록 저장됨 · 임시 자료 정리 대기' : '기록 저장됨'
    toast(state.recordingMessage + ' · ' + path)
  }, error => {
    state.recordingMessage = '정리 대기 · 저장한 기록에서 다시 시도할 수 있습니다.'
    toast('장면 기록 저장 실패 · ' + String(error))
  }).finally(() => {
    renderScreenState()
    if ($('#record-list')) void recordsPanel()
  })
}

screenShare.onCaptureStop = (stopped) => {
  if (stopped?.token && state.chatSessionId) personal.closeCoverage(state.chatSessionId, stopped.token, stopped.sourceKey, stopped.at ?? mediaNow())
  personal.resetShare()
  clearTimeout(titleSwitchTimer)
  if (state.mediaTurnSession && state.requestId) {
    void invoke('cancel_agent_turn', { id: state.requestId }).catch(() => {})
  }
  clearInterval(sceneTimer)
  const record = recording
  const at = stopped?.at ?? mediaNow()
  for (const line of captions?.records(at) || []) {
    timeline?.observe(line.end, 'lines', line)
  }
  shareNotes.stop(stopped?.token, at)
  checkShareNotes()
  const snapshot = record && timeline?.snapshot(record.startedAt, at)
  recording = null
  if (registeredShare === stopped?.token) {
    setMediaSession(registeredShare, false)
    registeredShare = null
  }
  timeline = null
  pendingAudio = []
  audioPull = null
  state.events?.endShare(stopped?.token)
  const saveCoverage = state.coverage?.end(stopped?.token, at)
  void state.events?.flush().catch(() => {})
  // Keep autonomous proactive agent running when screen sharing stops; clear only visual/media memory.
  director.onScreenShareStopped()
  cancelAllBackground('share_ended')
  clearSparkQueue('share_ended')
  sound.language = 'auto'
  state.languageChanging = false
  captions = null
  captionLoad++
  sound.sources = []
  state.audioSelection = ''
  const stopAudio = sound.stop()
  if (record) finishRecording(record, snapshot || { stoppedAt: at, scenes: [] }, stopAudio)
  updateMindStrip()
  return Promise.all([stopAudio, saveCoverage])
}

window.addEventListener('pagehide', () => {
  if (screenShare.active) void state.coverage?.end(screenShare.sessionToken, mediaNow())
})

async function changeRecording(enabled) {
  if (!enabled) {
    const record = recording
    recording = null
    state.recordingMessage = '기록을 끄고 임시 자료를 정리합니다.'
    try {
      await record?.discard()
      state.recordingMessage = ''
    } catch (error) {
      state.recordingMessage = '자료 정리 실패 · 저장한 기록에서 폐기할 수 있습니다.'
      toast(String(error))
    }
    renderScreenState()
    return
  }
  if (!screenShare.stream || !screenShare.sessionToken || recording) return
  const session = screenShare.sessionToken
  const record = new SessionRecord(invoke, {
    session,
    source: state.screenState.sourceName,
    startedAt: mediaNow(),
    audioToken: sound.token,
    conversationId: state.chatSessionId,
  }, Promise.all([shareRegistration, sound.transition]))
  recording = record
  state.recordingMessage = '기록 시작 중'
  try {
    await record.ready
    if (recording !== record || screenShare.sessionToken !== session) return
    state.recordingMessage = '기록 중 · 종료 후 장면과 전사를 텍스트로 저장합니다.'
  } catch (error) {
    if (recording === record) {
      recording = null
      state.recordingMessage = '기록 시작 실패'
      toast(String(error))
    }
  }
  renderScreenState()
}

function isProactiveActive() {
  return !proactiveOffReason()
}

function proactiveOffReason() {
  if (!state.connected) return 'model_disconnected'
  if (state.sessionSwitching) return 'session_switching'
  if (state.settings.proactiveEnabled === false) return 'setting_off'
  return state.sessionWatchMode === 'off' ? 'session_off' : null
}

function proactiveSelection() {
  return state.settings.proactiveEnabled !== false && (!screenShare.active || state.sessionWatchMode !== 'off')
}

function setProactiveSelection(enabled, shareToggle = false) {
  if (enabled && (shareToggle || state.settings.proactiveEnabled === false) && screenShare.active && state.sessionWatchMode === 'off') {
    state.sessionWatchMode = 'watch'
  }
  state.settings.proactiveEnabled = enabled
  if (!enabled) {
    cancelDecision(null, 'setting_off')
    clearSparkQueue('setting_off')
  }
}

function isSharingActive() {
  return Boolean(state.screenState.status === 'sharing' && screenShare.active)
}

function canObserveShare() {
  return state.connected && isSharingActive()
}

function visualObservationStatus() {
  if (!screenShare.active) return '공유 시작 시 관찰'
  const recent = director.lastVisualAt
    ? '마지막 관찰 ' + new Date(director.lastVisualAt).toLocaleTimeString('ko-KR') + ' · '
    : ''
  if (perceptionModality === 'visual') return recent + '화면 해석 중'
  if (state.screenState.status === 'delayed') return recent + '화면 수신 대기'
  if (state.busy && state.modelCapacity?.slots === 1) return recent + '답변 후 관찰 재개 · 모델 슬롯 1개'
  if (screenShare.state.videoError) return recent + '영상 인코딩 오류 · ' + screenShare.state.videoError
  if (screenShare.liveVideo?.observer.pending) return recent + '화면 관찰 대기'
  return recent + (lastVisualReason || '첫 화면 관찰 대기')
}

function importanceStatus(scores) {
  if (!scores) return '임베딩 준비 중'
  return `장면 ${Math.round(scores.scene * 100)}점 · 내용 ${Math.round(scores.content * 100)}점`
}

async function readModelCapacity() {
  state.modelCapacity = await invoke('model_capacity').catch(() => null)
}

function listeningStatus() {
  if (!sound.token) return '소리 공유 꺼짐'
  if (!lastAudioEvidence) return '공유한 소리 구간 대기'
  const { start, end, text, raw, hypothesis } = lastAudioEvidence
  const clock = at => new Date(at).toLocaleTimeString('ko-KR')
  return (raw ? '원음 청취 ' : '전사 후보 ') + clock(start) + '–' + clock(end) + ' · ' + text +
    (hypothesis ? ' · 추측: ' + hypothesis : '')
}

const coverageClock = new Intl.DateTimeFormat('ko-KR', { hour:'2-digit', minute:'2-digit', second:'2-digit', fractionalSecondDigits:2, hour12:false })

function renderSceneProgress() {
  const audioNote = $('#auxiliary-listening')
  if (audioNote) audioNote.textContent = listeningStatus()
  const node = $('#scene-progress')
  if (node && timeline) {
    const recorded = timeline.rows.reduce((count, row) => count + row.views.length, 0)
    node.textContent = [`화면 대기 ${screenShare.liveVideo?.observer.pending || 0} · 화면 관찰 ${recorded} · 미확인 ${timeline.dropped}`, perceptionIssue].filter(Boolean).join(' · ')
  }
  const recordStatus = $('#record-status')
  const coverageNode = $('#screen-coverage')
  if (coverageNode?.closest('details').open) {
    const summary = state.coverage?.recent(mediaNow())
    const rangeNode = $('#screen-coverage-gaps')
    if (summary) {
      const c = summary.counts
      coverageNode.textContent = `최근 ${Math.ceil((summary.until-summary.start)/1000)}초 · 0.25초 칸 기준 · 이미지 확인 ${c.image} · 동일 화면 ${c.same} · 영상 입력 ${c.clip} · 수신 후 미해석 ${c.unreviewed} · 건너뜀 ${c.skipped} · 수신 없음 ${c.noSample + c.unavailable}`
      const clock = at => at == null ? '없음' : coverageClock.format(at)
      const label = { unreviewed:'해석 미확인', skipped:'건너뜀', noSample:'표본 없음', unavailable:'수신 불가' }
      rangeNode.textContent = [`마지막 수신 ${clock(summary.lastCaptureAt)} · 최신 해석의 화면 시각 ${clock(summary.lastObservationAt)}`,
        ...summary.recentGaps.map(g => `${clock(g.start)}–${clock(g.end)} ${label[g.status]}`)].join(' / ')
    } else {
      coverageNode.textContent = '저장된 관찰 범위가 없습니다.'
      rangeNode.textContent = ''
    }
  }
  if (recordStatus) recordStatus.textContent = state.recordingMessage || ''
  const recordingToggle = $('#save-scene-notes')
  if (recordingToggle) recordingToggle.checked = Boolean(recording)
}

function cancelPerception(modality = null) {
  if (listeningRequestId && modality !== 'visual') {
    const id = listeningRequestId
    listeningRequestId = null
    observingAudio = null
    void invoke('cancel_initiative', { id }).catch(() => {})
  }
  if (!perceiveRequestId || (modality && modality !== perceptionModality)) return
  const id = perceiveRequestId
  perceiveRequestId = null
  perceptionModality = null
  if (!listeningRequestId) observingAudio = null
  void invoke('cancel_initiative', { id }).catch(() => {})
  updateCompanionBadge()
}

function clearSparkQueue(reason) {
  for (const item of sparkQueue) item.trace?.('end', reason)
  sparkQueue = []
}

function cancelDecision(onlyKind = null, reason = 'cancelled') {
  if (!decideRequestId) return
  if (onlyKind && decideKind !== onlyKind) return
  const id = decideRequestId
  decidingSpark?.trace?.('end', reason)
  decidingSpark = null
  decideRequestId = null
  decideKind = null
  void invoke('cancel_initiative', { id }).catch(() => {})
  updateCompanionBadge()
}

function cancelAllBackground(reason) {
  cancelPerception()
  cancelDecision(null, reason)
}

function stopSpeech() {
  if (typeof window !== 'undefined' && 'speechSynthesis' in window) {
    try { window.speechSynthesis.cancel() } catch {}
  }
  if (state.speaking) {
    state.speaking = false
    updateCompanionBadge()
  }
}

function toSpokenKorean(text) {
  return String(text || '')
    .replace(/```[\s\S]*?```/g, ' ')
    .replace(/^---[\s\S]*$/m, ' ')
    .replace(/\/(?:apply|run)\s+\S+/g, ' ')
    .replace(/https?:\/\/\S+/g, '링크')
    .replace(/[*_`~#>]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
    .slice(0, 260)
}

function speakReply(text) {
  if (!state.settings.voiceEnabled || typeof window === 'undefined' || !('speechSynthesis' in window)) return
  const spoken = toSpokenKorean(text)
  if (!spoken) return
  try {
    window.speechSynthesis.cancel()
    const utterance = new SpeechSynthesisUtterance(spoken)
    utterance.lang = 'ko-KR'
    utterance.rate = 1.04
    const voices = window.speechSynthesis.getVoices?.() || []
    const koVoice = voices.find(v => v.lang?.toLowerCase().startsWith('ko'))
    if (koVoice) utterance.voice = koVoice
    utterance.onstart = () => { state.speaking = true; updateCompanionBadge() }
    utterance.onend = utterance.onerror = () => {
      state.speaking = false
      personal.wake()
      updateCompanionBadge()
      if (sparkQueue.length) setTimeout(() => { void drainSparkQueue() }, 400)
    }
    window.speechSynthesis.speak(utterance)
  } catch {}
}

function companionStatusLabel() {
  const audioKindMap = {
    speech: ' · 🎧 말소리',
    music: ' · 🎵 음악',
    sfx: ' · 🔊 효과음',
    ambient: ' · 🎧 배경음',
    silent: ' · 🎧 대기',
  }
  const audioTag = sound.token
    ? (audioKindMap[sound.liveStatus?.kind] || ' · 🎧 대기')
    : ''
  if (state.speaking) {
    return perceiveRequestId ? 'AIRI · 음성 발화 · 병렬 인지' : 'AIRI · 음성 발화 중'
  }
  if (state.busy) {
    if (state.activeTool) return `AIRI · 도구 (${state.activeTool})`
    return perceiveRequestId ? 'AIRI · 생각 중 · 병렬 인지' : 'AIRI · 생각 중'
  }
  if (decideKind === 'decide') {
    return perceiveRequestId ? `AIRI · 스파크 판단 · 병렬 인지${audioTag}` : `AIRI · 스파크 판단 중${audioTag}`
  }
  if (perceiveRequestId) return `AIRI · 조용히 인지 중${audioTag}`
  if (director.mode === 'briefing' && director.briefingUntil > mediaNow()) {
    const left = Math.max(1, Math.ceil((director.briefingUntil - mediaNow()) / 1000))
    return `AIRI · 실시간 브리핑 (${left}초${audioTag})`
  }
  if (director.mode === 'briefing') return `AIRI · 실시간 브리핑${audioTag}`
  if (state.awaitingWindowChoice) return 'AIRI · 공유할 창 선택 대기'
  if (['sharing', 'preparing'].includes(state.screenState.status)) {
    if (isProactiveActive()) return `AIRI · 자율 관찰${audioTag}`
    const scene = state.screenState.decision?.scene
    return scene && scene !== 'unknown' ? `AIRI · 관찰 (${scene})` : 'AIRI · 화면 관찰 중'
  }
  if (isProactiveActive()) {
    return state.settings.desktopAwareness !== false ? 'AIRI · 자율 동반 (상시)' : 'AIRI · 자율 동반 (대화)'
  }
  return state.connected ? 'AIRI · 대기' : 'AIRI · 연결 대기'
}

function updateMindStrip() {
  const strip = $('#mind-strip')
  const textEl = $('#mind-strip-text')
  const reopenBtn = $('#mind-strip-show')
  if (!strip || !textEl) return
  strip.hidden = Boolean(state.mindStripHidden)
  if (reopenBtn) reopenBtn.hidden = !state.mindStripHidden

  if (!state.connected) {
    textEl.textContent = '🧠 연결 대기 · 로컬 Gemma 모델 연결 시 자율 동반이 시작됩니다'
    return
  }
  if (state.settings.proactiveEnabled === false && !isSharingActive()) {
    textEl.textContent = '먼저 말하기 꺼짐'
    return
  }
  const parts = []
  if (isSharingActive()) {
    const src = screenShare.lastWindowTitle || state.screenState.sourceName || '공유 화면'
    parts.push(`👀 ${src.slice(0, 34)}`)
    const latest = director.memory.latest()
    if (latest) {
      const msTag = director.lastPerceiveMs ? ` (${(director.lastPerceiveMs / 1000).toFixed(1)}초)` : ''
      const recent = freshForComment(screenShare.samples, director.memory.latestEntry().at, mediaNow())
      parts.push(`🧠 ${recent ? '' : '이전 관찰 · '}${latest}${msTag}`)
    } else {
      parts.push('🧠 화면·소리 인지 준비 중')
    }
    if (state.settings.proactiveEnabled === false) parts.push('먼저 말하기 꺼짐')
  } else if (state.settings.desktopAwareness !== false && director.focusGate.lastSettled) {
    const s = director.focusGate.lastSettled
    const titlePart = s.title ? ` · ${s.title.slice(0, 32)}` : ''
    parts.push(`💻 ${s.appName || '데스크톱'}${titlePart}`)
  } else {
    parts.push('🧠 상시 자율 동반 대기 (이벤트·의도 기반)')
  }

  const activeIntent = director.mind.intentions.at(-1)
  if (activeIntent) {
    parts.push(`💭 지켜보는 중: ${(activeIntent.watchFor || activeIntent.thought).slice(0, 34)}`)
  } else if (director.lastDecisionNote) {
    parts.push(director.lastDecisionNote)
  }
  textEl.textContent = parts.join(' · ')
}

function updateCompanionBadge() {
  screenShare.setForegroundBusy(Boolean(state.busy || perceiveRequestId || decideRequestId || shareNotes.writing))
  const observation = $('#screen-observation-status')
  if (observation) observation.textContent = visualObservationStatus()
  const badge = $('#companion-badge')
  const text = $('#companion-state-text')
  if (text) text.textContent = companionStatusLabel()
  if (badge) {
    const active = state.speaking || state.busy || Boolean(perceiveRequestId) || Boolean(decideRequestId) || isProactiveActive() || state.screenState.status === 'sharing'
    badge.classList.toggle('active', active)
  }
  const voiceBtn = $('#voice-toggle-button')
  if (voiceBtn) {
    voiceBtn.textContent = state.settings.voiceEnabled ? (state.speaking ? '🔊 발화 중' : '🔊 음성 켜짐') : '음성 꺼짐'
  }
  updateMindStrip()
}

function syncProactiveLoops() {
  checkShareNotes()
  const active = isProactiveActive()
  screenShare.liveCompanionMode = canObserveShare()
  void screenShare.setMemorySearchEnabled(Boolean(state.useScreenMemory))

  if (active && state.settings.desktopAwareness !== false) {
    if (!desktopPollTimer) {
      desktopPollTimer = setInterval(() => { void pollDesktopActivity() }, 1500)
      void pollDesktopActivity()
    }
  } else {
    clearInterval(desktopPollTimer)
    desktopPollTimer = null
    director.contextBus.clear('desktop:focus')
  }
  if (canObserveShare()) {
    if (!sensoryPollTimer) {
      sensoryPollTimer = setInterval(() => {
        void runSilentPerception()
        void drainSparkQueue()
      }, 800)
      queueMicrotask(() => { void runSilentPerception() })
    }
  } else {
    clearInterval(sensoryPollTimer)
    sensoryPollTimer = null
  }
  const checkbox = $('#initiative-toggle')
  if (checkbox) checkbox.checked = proactiveSelection()
  updateCompanionBadge()
}

async function pollDesktopActivity() {
  if (!isProactiveActive() || state.settings.desktopAwareness === false) return
  try {
    const snap = await invoke('desktop_activity_snapshot')
    if (!snap || !isProactiveActive() || state.settings.desktopAwareness === false) return
    lastDesktopSnapshot = snap
    const sparks = director.onDesktopSnapshot(snap, { sharing: isSharingActive() })
    updateMindStrip()
    for (const spark of sparks) {
      enqueueSpark(spark)
    }
  } catch {}
}

function enqueueSpark(spark) {
  if (!spark) return
  if (!isProactiveActive() || !personal.allowed()) {
    spark.trace?.('end', proactiveOffReason() || 'user_silence_rule')
    return
  }
  const now = mediaNow()
  sparkQueue = sparkQueue.filter(item => {
    const same = item.type === spark.type && (!spark.payload?.eventId || item.payload?.eventId === spark.payload.eventId)
    const reason = now - item.at > 15_000 ? 'queue_expired' : same ? 'replaced' : null
    if (reason) item.trace?.('end', reason)
    return !reason
  })
  sparkQueue.push(spark)
  if (sparkQueue.length > 2) {
    const ordinary = sparkQueue.findIndex(item => !item.urgent)
    sparkQueue.splice(Math.max(ordinary, 0), 1)[0].trace?.('end', 'queue_limit')
  }
  spark.trace?.('queued', 'eligible')
  void drainSparkQueue()
}

function pullObservationAudio(now) {
  if (audioPull || !sound.token || !sound.liveAudioEnabled || !nativeAudioSupported) return
  const status = sound.liveStatus
  if (!status || status.kind === 'silent' || status.kind === 'ambient') return
  const token = sound.token
  const share = screenShare.sessionToken
  const request = sound.pullLiveAudio({
    maxMs: LIVE_AUDIO_WINDOW_MS, sinceMs: Math.max(0, lastRoutedAudioEndMs - 250), untilMs: now,
  })
  audioPull = request
  void request.then(result => {
    const clip = result?.clip
    if (clip?.wavBase64 && token === sound.token && share === screenShare.sessionToken) {
      queueAudio({ start: clip.startMs, end: clip.endMs, complete: false, source: 'audio-observation', clip, hint: result.hint })
    }
  }).finally(() => { if (audioPull === request) audioPull = null })
}

function commentBlocker(shareId, event, modality, at, now, readyAt, options) {
  if (!screenShare.active || shareId !== screenShare.sessionToken) return 'share_ended'
  if (!isSharingActive()) return 'capture_unavailable'
  if (now < at) return 'clock_mismatch'
  if (event && event.source !== eventScope().source.trim().slice(0, 180)) return 'source_changed'
  if (event && ['confirmed', 'correction'].includes(event.state)) {
    if (now - at > 15_000) return 'capture_expired'
    return state.events?.superseded(event, at) ? 'superseded' : null
  }
  if (options?.recentEvent && event && state.events?.superseded(event, at)) return 'superseded'
  return commentExpiry(modality === 'audio' ? [] : screenShare.samples, at, now, readyAt, options)
}

async function runSilentPerception({ spareAudio = false } = {}) {
  if (!canObserveShare() || !state.events) return
  const now = mediaNow()
  if (!spareAudio) pullObservationAudio(now)
  const spare = state.modelCapacity?.slots >= 2 && !state.busy && !decideRequestId && !shareNotes.writing
  if (spareAudio && (!spare || listeningRequestId || observingAudio || !pendingAudio.length)) return
  if (!spareAudio && spare && pendingAudio.length && !observingAudio) void runSilentPerception({ spareAudio: true })
  if ((!spareAudio && perceiveRequestId) || personal.verifying || (state.busy && state.modelCapacity?.slots === 1)) return
  if (decidingSpark && state.modelCapacity?.slots === 1) return
  const scope = eventScope()
  const book = timeline
  const events = state.events
  const video = screenShare.liveVideo
  if (!video) return
  video.queue.prune(now)
  pendingAudio = pendingAudio.filter(item => now - item.end <= 15_000 && item.scope?.source === scope.source)
  const audioTurn = spareAudio || (!listeningRequestId && pendingAudio.length && (lastObservationWasVisual || !video.observer.pending))
  const item = audioTurn ? null : video.observer.take(now, video.queue)
  const sample = (audioTurn || (!item && !listeningRequestId)) ? pendingAudio.shift() : null
  if (!item && !sample) return
  const batch = item?.batch
  const captureGeneration = video.observer.generation
  const frame = batch ? screenShare.frames.findLast(f => f.importanceScope === item.scope && f.capturedAt <= batch.end) : item?.frame
  if (item && !frame) return
  const samples = item && !batch ? [...(item.before ? [item.before] : []), { frame, at: item.at }] : []
  const view = item && { frame, at: item.at, scope, scopeId:video.scopeId,
    ...(batch ? { video: { start: batch.start, end: batch.end, frames: batch.frames, segments: batch.blocks.length,
      ...(screenShare.videoRegion ? { cropped: true } : {}) } } : {
      coverage: { frames: samples.map(s => ({ frameId: s.frame.id, at: s.at })), skipped: Math.min(60,
        item.before ? screenShare.frames.filter(f => f.capturedAt > item.before.at && f.capturedAt < item.at).length : 0) },
    }) }
  const previousView = video.observer.lastConfirmed
  const historical = Boolean(view && previousView && view.at < previousView.at)
  const samePixels = Boolean(view && !batch && !item.before && previousView?.frame.image === frame.image)
  let recorded = false
  if (!spareAudio) lastObservationWasVisual = Boolean(view)
  director.checkBriefingExpiry(now)
  if (director.briefingCompleted) {
    director.briefingCompleted = false
    updateCompanionBadge()
    toast('요청하신 실시간 브리핑 구간이 끝났습니다.')
  }

  const audio = sound.token
  const modality = view ? 'visual' : 'audio'
  const nearby = sample && events.audioTarget(scope.shareId, sample)
  const target = nearby && nearby.source === (sample.scope || scope).source.trim().slice(0, 180) ? nearby : null
  const observedAt = view?.at ?? sample.end
  const capturedScope = view?.scope || sample?.scope || scope
  const id = crypto.randomUUID()
  const startedAt = performance.now()
  const stillValid = () => (spareAudio ? listeningRequestId : perceiveRequestId) === id && screenShare.sessionToken === scope.shareId &&
    state.events === events && screenShare.active && screenShare.liveVideo === video &&
    (sample ? sound.token === audio : video.observer.generation === captureGeneration)
  if (spareAudio) listeningRequestId = id
  else { perceiveRequestId = id; perceptionModality = modality }
  if (sample) observingAudio = sample
  updateCompanionBadge()

  try {
    const briefLines = []
    if (view && director.goal) briefLines.push('[사용자 감시 목표] ' + director.goal)
    const start = item?.before?.at ?? batch?.start ?? observedAt
    const prior = view ? events.previousViews({ cutoff: now, start, shareId: scope.shareId,
      from: Math.max(screenShare.regionSince || 0, start - 30_000), source: capturedScope.source.trim().slice(0, 180) }) : []
    if (prior.length) briefLines.push('[직전 관찰 기록 · 참고] ' + JSON.stringify(prior.map(event => ({
      at: event.at, visual: event.visual?.text?.slice(0, 110), audioGist: event.audio.at(-1)?.text?.slice(0, 64),
    }))))
    if (view) {
      if (batch) briefLines.push('[동작 순서 재확인] ' + new Date(batch.start).toISOString() + ' ~ ' + new Date(batch.end).toISOString())
    } else {
      briefLines.push('[소리 구간] ' + new Date(sample.start).toISOString() + ' ~ ' + new Date(sample.end).toISOString())
      if (sample.text) briefLines.push('[자동 전사 후보] ' + JSON.stringify(sample.text.slice(0, 220)))
      const speech = events.situation(capturedScope, sample.start).speech
      if (speech.length) briefLines.push('[직전 발화 요지] ' + JSON.stringify(speech.map(line => line.gist)))
    }

    const evidence = [{ type: 'text', text: briefLines.join('\n') }]
    if (batch) evidence.push(await videoInput(batch))
    else if (view) evidence.push(...visualSequenceParts(samples))
    if (!stillValid()) return
    if (sample?.clip) evidence.push({ type: 'input_audio', input_audio: { data: sample.clip.wavBase64, format: 'wav' } })
    const watches = view ? personal.nextWatches() : []
    const perception = await invoke('perceive_scene', {
      id, modality, evidence, liveImages: Boolean(view && !batch), sequence: samples.length === 2, spareAudioSlot: spareAudio,
      watches: watches.map(watch => [watch.subject, watch.targetName].filter(Boolean).join(' · ')),
    })
    if (!stillValid()) return
    if (!perception) {
      if (spareAudio && !sample.retried && now - sample.end <= 10000) queueAudio({ ...sample, retried: true })
      return
    }
    perceptionIssue = ''
    const receivedAt = mediaNow()
    director.lastPerceiveMs = Math.round(performance.now() - startedAt)
    let event
    let proofFrame
    let nominationIssue, rawCandidate
    if (view) {
      perception.heard = ''
      if (!batch && !perception.commentDelta && ['new_content', 'turning_point', 'alert'].includes(perception.change)) {
        const before = prior.at(-1)?.visual?.text
        if (before && before !== perception.fact) perception.commentDelta = before.slice(0, 72) + ' → ' + perception.fact
      }
      rawCandidate = Boolean(perception.commentDelta?.trim())
      const previousDelta = video.lastNomination?.delta
      const evidenceIssue = videoNominationIssue(perception, samePixels,
        prior.at(-1), previousDelta, false, !batch && perception.change === 'minor')
      perception.commentCandidate = !evidenceIssue
      nominationIssue = historical ? 'historical_backfill' : evidenceIssue
      if (!historical) {
        video.lastNomination = { end: observedAt, delta: perception.commentDelta || null }
        director.markPerceived(view.frame, null, observedAt)
      }
      event = events.recordView(capturedScope, id, view, receivedAt, perception)
      proofFrame = view.frame
      book?.recordView(view, perception.fact, { id: event?.id || id, committedAt: receivedAt,
        withAudio: false, change: perception.change })
      recorded = Boolean(event)
      if (recorded) state.coverage?.observe(video.scopeId, view, Boolean(event.visual?.text))
      if (recorded && !historical) {
        video.observer.lastConfirmed = view
        for (const captured of screenShare.samples) {
          if (captured.at >= view.at) trackConfirmedPixels(events, scope.shareId, captured, video.scopeId)
        }
        screenShare.confirmVisual(frame, perception)
        lastVisualReason = batch ? '동작 영상 ' + ((batch.end - batch.start) / 1000).toFixed(1) + '초' :
          (item.before ? '변화 전후 이미지 2장' : '현재 이미지 1장')
      }
      if (recorded && perception.needsMotion) video.observer.requestMotion(item)
    } else {
      perception.fact = ''
      perception.activity = personal.activity
      const overlaps = events.overlapsVisual(target, sample)
      perception.referenceEventId = overlaps ? target.id : undefined
      perception.audioRelation = overlaps ? 'overlap' : 'unknown'
      // Audio can revise the listening notes, but cannot confirm a visual event or deliver a watch.
      perception.state = 'observed'
      perception.commentCandidate = false
      perception.importance = 'normal'
      perception.matches = []

      lastRoutedAudioEndMs = Math.max(lastRoutedAudioEndMs, sample.end)
      if (sample.clip) {
        sound.lastSentAudioAt = receivedAt
        sound.lastSentDurationMs = sample.clip.durationMs
      }
      event = events.recordAudio(capturedScope, id, sample, receivedAt, perception, target)
      if (event && sample.clip) {
        book?.recordHeard(sample.clip, perception.heard, {
          id: event.id, committedAt: receivedAt, frameId: event.visual?.frameId,
        })
      }
      if (event) lastAudioEvidence = { start: sample.start, end: sample.end, text: perception.heard,
        raw: Boolean(sample.clip), hypothesis: perception.audioHypothesis }
    }
    if (!event || sample) return
    const row = book?.row(event.at)
    const proof = { sessionId: state.chatSessionId, shareId: scope.shareId, source: event.source,
      recordId: recording?.id || null, sceneId: row ? 'scene-' + row.start : null, revision: event.revision,
      eventId: event.id, frameId: proofFrame.id, at: observedAt, observedAt,
      imageAtMs: proofFrame.capturedAt, committedAt: receivedAt, fact: perception.fact }
    personal.observe(perception, watches, proof, view.frame.image, null)
    const trace = beginTrace(scope.shareId, event.id, observedAt, receivedAt)
    trace('observation', nominationIssue || 'observer_result', { enabled: isProactiveActive(), rawCandidate,
      nominated: !nominationIssue, change: perception.change, priorCount: prior.length, samePixels,
      settingOn: state.settings.proactiveEnabled !== false, shareMode: state.sessionWatchMode || 'default',
      delta: perception.commentDelta || '', inputKind: item.kind, inputFrames: batch?.frames ?? samples.length, scopeId:video.scopeId,
      beforeAt: start, requestStartedAt: now, cropped: Boolean(screenShare.videoRegion) })
    if (nominationIssue) {
      director.onSensoryPerception(perception, receivedAt, { observedAt, nominationIssue })
      trace('end', nominationIssue)
      updateMindStrip()
      return
    }
    const recentEvent = event.commentCandidate && perception.change !== 'alert'
    const blocked = commentBlocker(scope.shareId, event, modality, observedAt, receivedAt, receivedAt, { recentEvent })
    if (blocked) {
      trace('end', blocked)
      director.memory.record(observedAt, perception)
      updateMindStrip()
      return
    }
    const spark = director.onSensoryPerception(perception, receivedAt, { observedAt })
    renderSceneProgress()
    const memoEl = $('#transcript-status')
    if (memoEl && director.memory.latest()) memoEl.textContent = '최근 인지 · ' + director.memory.latest()
    updateMindStrip()
    if (spark) {
      spark.payload = { ...spark.payload, eventId: event.id, shareId: scope.shareId, modality, readyAt: receivedAt, recentEvent }
      spark.trace = trace
      enqueueSpark(spark)
    } else trace('end', 'observer_filtered', { detail: director.lastDecisionNote })
  } catch (error) {
    if (!stillValid()) return
    const detail = String(error)
    if (sample && audio && detail.includes('audio_input_unsupported')) await useWhisperFallback(audio)
    else perceptionIssue = (view ? '영상 해석 오류 · ' : '보조 청취 오류 · ') + detail.slice(0, 160)
  } finally {
    if (item && !recorded && screenShare.liveVideo === video && video.observer.generation === captureGeneration &&
        screenShare.sessionToken === scope.shareId) video.observer.retry(item, mediaNow())
    if ((spareAudio ? listeningRequestId : perceiveRequestId) === id) {
      if (spareAudio) listeningRequestId = null
      else { perceiveRequestId = null; perceptionModality = null }
      if (observingAudio === sample) observingAudio = null
      personal.wake()
      renderSceneProgress()
      updateCompanionBadge()
      if (video.observer.pending || pendingAudio.length) queueMicrotask(() => { void runSilentPerception() })
    }
  }
}

async function drainSparkQueue() {
  if (!sparkQueue.length) return
  const now = mediaNow()
  const expiry = (spark, at, requestedAt = at, recentEvent = spark.payload?.recentEvent) => {
    return spark.payload?.shareId ? commentBlocker(spark.payload.shareId,
    state.events?.events.get(spark.payload.eventId), spark.payload.modality, spark.at, at, spark.payload.readyAt,
    { recentEvent, requestedAt })
    : at - spark.at > 15_000 ? 'queue_expired' : null
  }
  sparkQueue = sparkQueue.filter(spark => {
    const reason = expiry(spark, now)
    if (reason) spark.trace?.('end', reason)
    return !reason
  })
  if (!sparkQueue.length) return
  if (!isProactiveActive() || !personal.allowed()) {
    clearSparkQueue(proactiveOffReason() || 'user_silence_rule')
    return
  }
  const sharing = isSharingActive()
  const waitFor = personal.running || personal.noticeDue ? 'watch_priority' : decideRequestId ? 'decision_busy'
    : shareNotes.writing ? 'archive_due' : state.busy ? 'user_answer'
    : state.settings.voiceEnabled && sound.liveStatus?.kind === 'speech' && sound.liveStatus.voicedNow ? 'shared_speech'
    : director.dispatchBlocker(sparkQueue[0], now, { sharing, speaking: state.speaking,
        draftText: $('#draft')?.value, userActiveAt, gapFactor: personal.gap() })
  if (waitFor) {
    sparkQueue[0].trace?.('deferred', waitFor)
    if (waitFor === 'shared_speech' && !sparkSpeechTimer) {
      sparkSpeechTimer = setTimeout(() => { sparkSpeechTimer = null; void drainSparkQueue() }, 250)
    }
    return
  }

  const spark = sparkQueue.shift()
  decidingSpark = spark
  spark.trace?.('decision_requested', spark.payload?.recentEvent ? 'recent_event' : 'current_scene')
  let reviewing = false
  let displayedId = null
  const id = crypto.randomUUID()
  const startedAt = performance.now()
  decideRequestId = id
  decideKind = 'decide'
  updateCompanionBadge()

  try {
    const events = state.events
    const event = events?.events.get(spark.payload?.eventId)
    let previous = []
    let supportingSound = []
    if (sharing && event) {
      const related = events.search({ current: event, cutoff: now })
      const continuity = events.continuity({ cutoff: now, before: event.at, shareId: event.shareId, limit: 2 })
      previous = [...new Map([...related, ...continuity.evidence].map(item => [item.id, item])).values()]
        .slice(0, 4).sort((a, b) => a.at - b.at)
      if (spark.payload?.perception?.commentDelta && spark.type === 'spark:sensory_salience') {
        previous = previous.filter(item => ['proposal', 'confirmed', 'correction'].includes(item.state)).slice(-2)
      }
      if (event.visual && sound.token) {
        supportingSound = events.situation(event, now).speech.filter(line =>
          line.start <= event.at && line.end >= (event.visual.video?.start ?? event.visual.coverage?.frames[0]?.at ?? event.at) - 5000)
      }
    }
    const eventStillCurrent = () => {
      if (!event) return true
      const latest = events.events.get(event.id)
      return state.events === events && latest && (latest.revision === event.revision ||
        (spark.payload?.recentEvent && latest.visual?.frameId === event.visual?.frameId &&
          latest.visual?.text === event.visual?.text && latest.state === event.state))
    }
    const contextPrompt = director.buildSparkPrompt(spark, {
      messages: state.messages,
      sessionChatStart,
      sharing,
      audioHint: '',
    })
    const situation = event && events.situation(event, now, [], Boolean(sound.token), { recipient: 'initiative' })
    const records = situation ? situationParts(situation).filter(part => part.airi_record_key) : []
    const recordKeys = records.map(part => part.airi_record_key)
    if (event?.visual) recordKeys.push('v/' + event.id + '/' + event.visual.frameId)
    spark.trace?.('responder_input', 'stored_records', { recordKeys: [...new Set(recordKeys)] })
    const decision = await invoke('decide_spark_action', {
      id,
      contextPrompt: [contextPrompt, spark.payload?.recentEvent
        ? '[발화 시점] 막 지나간 근거 구간의 사건을 회고한다. 그 장면이 지금도 보인다고 가정하지 않는다.' : '',
        eventContext(event, previous),
        ...records.map(part => part.text),
        supportingSound.length ? '[같은 시간대 보조 청취 · 인과관계 미확정] ' + JSON.stringify(supportingSound) : '',
        personal.contextText(),
        '맡겨 둔 알림은 앱이 별도로 전달한다. 같은 알림을 일반 코멘트로 반복하지 않는다.',
        spark.payload?.perception?.commentDelta ? '[이번 발화의 근거] ' + spark.payload.perception.commentDelta +
          '\n이 전개를 짚는다. 이전 기록이나 이미 한 말을 이번 장면으로 바꾸어 말하지 않는다. 아직도 화면에 보인다고 단정하지 말고, 확인한 일에 대해 말한다.' : '',
      ].filter(Boolean).join('\n'),
    })
    if (decideRequestId !== id) return
    if (!decision) { spark.trace?.('end', 'model_unavailable'); return }
    if (event) events.acknowledge(event.shareId, 'initiative', recordKeys)
    spark.trace?.('model_decision', 'e4b', { action: decision.action, detail: decision.reason,
      ...(decision.action === 'speak' ? { draft: decision.message } : {}) })
    if (decision.action === 'stay_silent') {
      director.applySparkDecision(decision, spark, mediaNow(), { sharing })
      spark.trace?.('end', 'stay_silent')
      updateMindStrip()
      return
    }
    const afterModel = expiry(spark, mediaNow(), now) || proactiveOffReason()
    if (afterModel) { spark.trace?.('end', afterModel); return }
    director.lastDecideMs = Math.round(performance.now() - startedAt)

    // Barge-in check: if user started typing or chatting during the decision, do not interrupt!
    const playingSpeech = state.settings.voiceEnabled && sound.liveStatus?.kind === 'speech' && sound.liveStatus.voicedNow
    if (state.busy || state.speaking || playingSpeech || ($('#draft')?.value || '').trim()) {
      if (decision?.action === 'hold_thought') {
        director.applySparkDecision(decision, spark, mediaNow(), { sharing })
      }
      spark.trace?.('end', state.busy ? 'user_answer' : playingSpeech ? 'shared_speech' : state.speaking ? 'assistant_speaking' : 'user_typing')
      updateMindStrip()
      return
    }

    if (!personal.allowed(decision.message)) { spark.trace?.('end', 'user_silence_rule'); return }
    let retrospective = spark.payload?.recentEvent
    if (decision.action === 'speak' && event?.visual && spark.payload?.perception?.commentDelta) {
      reviewing = true
      spark.trace?.('draft_review_requested', 'grounding_and_repetition')
      const verdict = await invoke('review_video_comment', { id, review: {
        change: spark.payload.perception.commentDelta, fact: event.visual.text, draft: decision.message,
        previousMessages: director.recentMessages.slice(-3), audioGists: supportingSound.map(line => line.gist),
        topics: personal.topics,
      } })
      reviewing = false
      if (decideRequestId !== id) return
      spark.trace?.('draft_review', verdict || 'review_unavailable')
      if (!['observed_event', 'current_scene'].includes(verdict)) {
        spark.trace?.('end', verdict || 'review_unavailable')
        return
      }
      retrospective = retrospective && verdict === 'observed_event'
    } else if (decision.action === 'speak' && personal.topics.length &&
        !await invoke('check_comment_topics', { id, draft: decision.message, topics: personal.topics })) {
      spark.trace?.('end', 'topic_rule')
      return
    }
    if (decideRequestId !== id) return
    const finalBlocker = expiry(spark, mediaNow(), now, retrospective) || proactiveOffReason() ||
      (personal.noticeDue && 'watch_priority') || (!personal.allowed(decision.message) && 'user_silence_rule') ||
      (state.busy && 'user_answer') || (state.speaking && 'assistant_speaking') || ($('#draft')?.value.trim() && 'user_typing')
    if (finalBlocker) { spark.trace?.('end',finalBlocker); return }
    if (!eventStillCurrent()) {
      spark.trace?.('deferred', 'evidence_revised')
      sparkQueue.unshift(spark)
      return
    }
    const applied = director.applySparkDecision(decision, spark, mediaNow(), { sharing })
    updateMindStrip()
    if (!applied?.spoken) {
      spark.trace?.('end', decision.action === 'speak' ? 'draft_filtered' : decision.action, { detail: director.lastDecisionNote })
      return
    }

    const message = { id: crypto.randomUUID(), role: 'assistant', content: applied.spoken, activity: personal.activity,
      sources: event ? [...new Map([event, ...events.recordsForKeys(recordKeys), ...previous]
        .map(item => [item.id, events.source(item)])).values()] : [] }
    state.messages.push(message)
    decorateMessage(addMessage('assistant', applied.spoken), message)
    displayedId = message.id
    personal.recordComment()
    speakReply(applied.spoken)
    spark.trace?.('displayed', 'chat', { messageId: message.id })
    await saveSessionMessages()
    spark.trace?.('end', 'delivered', { messageId: message.id })
  } catch (error) {
    const detail = String(error)
    const reason = displayedId ? 'message_save_failed' : reviewing ? 'review_error' :
      detail.startsWith('truncated_model_decision:') ? 'model_truncated'
      : detail.startsWith('invalid_model_decision:') ? 'invalid_model_decision' : 'decision_error'
    spark.trace?.('end', reason, { detail: detail.slice(0, 150) })
  } finally {
    if (decidingSpark === spark) decidingSpark = null
    if (decideRequestId === id) {
      decideRequestId = null
      decideKind = null
      updateCompanionBadge()
      if (sparkQueue.length) {
        setTimeout(() => { void drainSparkQueue() }, 300)
      }
    }
  }
}

async function runPostChatFollowup(userText, assistantText) {
  if (!isProactiveActive() || !personal.allowed() || personal.running || personal.noticeDue || decideRequestId || shareNotes.writing || state.busy) return
  const cleanUser = String(userText || '').trim()
  const cleanAssistant = String(assistantText || '').trim()
  if (cleanUser.length < 3) return

  const id = crypto.randomUUID()
  decideRequestId = id
  decideKind = 'followup'
  try {
    const summary = `사용자: ${cleanUser.slice(0, 260)}\nAIRI: ${cleanAssistant.slice(0, 260)}`
    const plan = await invoke('plan_followup', { id, conversationSummary: summary })
    if (decideRequestId !== id) return
    if (plan) {
      director.onFollowupPlan(plan, mediaNow())
      updateMindStrip()
    }
  } catch {} finally {
    if (decideRequestId === id) {
      decideRequestId = null
      decideKind = null
      updateCompanionBadge()
      if (sparkQueue.length) setTimeout(() => { void drainSparkQueue() }, 150)
    }
  }
}

function toast(text) {
  $('#toast').textContent = text
  $('#toast').hidden = false
  clearTimeout(toastTimer)
  toastTimer = setTimeout(() => { $('#toast').hidden = true }, 4000)
}

function displayModel() {
  return state.settings.model.includes('gemma-4-E4B') ? 'Gemma 4 E4B · 로컬' : state.settings.model
}

function sync() {
  $('#model-button').textContent = state.settings.model ? `${displayModel()} ▾` : 'AI 모델 연결 ▾'
  $('#connect-hint').hidden = state.connected
  $('#connect-hint strong').textContent = state.connected ? '로컬 모델 연결됨' : state.connectionError || '대화 모델을 연결해 주세요'
  $('#connect-hint p').textContent = state.connected ? `${displayModel()} · ${state.settings.baseUrl}` : '설정에서 llama.cpp 서버 주소와 모델을 확인하세요.'
  $('#connect-button').textContent = state.connected ? '연결 설정' : '모델 연결'
  $('#input-status').textContent = `로컬 모델 ${state.connected ? '연결됨' : '연결 확인 필요'} · Enter 전송 / Shift + Enter 줄바꿈`
  $('#attachment-label').textContent = state.attachment ? `첨부 이미지 · ${state.attachment.name}` : ''
  $('#draft').disabled = state.busy
  $('#chat-form button[type="submit"]').disabled = state.busy
  $('#chat-form button[type="submit"]').textContent = state.busy ? '응답 중…' : '전송 ↑'
  updateCompanionBadge()
  renderScreenState()
}

function formatKeyFrameMemory(screen) {
  const usedMb = ((screen.keyFrameBytes || 0) / (1024 * 1024)).toFixed(1)
  const capMb = Math.round((screen.maxKeyFrameBytes || 96 * 1024 * 1024) / (1024 * 1024))
  return `검색 벡터 ${screen.vectorCount || 0}개 · 핵심 장면 ${screen.keyFrameCount || 0}개 (${usedMb}/${capMb} MiB)`
}

function renderScreenState() {
  renderSceneProgress()
  updateCompanionBadge()
  const sharing = ['source-select', 'preparing', 'sharing', 'delayed'].includes(state.screenState.status)
  $('#share-badge').innerHTML = sharing
    ? '<div class="pill"><button data-open="share">● 화면 공유 중</button><span>·</span><button data-action="stop-share">중지</button></div>'
    : ''
  const profileCount = (state.settings.userProfile || []).filter(s => s.trim()).length
  const profileTag = profileCount ? ` · 고정 기억 ${profileCount}줄` : ''
  const audioTag = sound.token
    ? (sound.lastTranscript ? ` · 전사 후보 ${sound.lastTranscript.slice(0, 48)}` : ` · 🎧 ${sound.transcriptStatus || '음성 대기'}`)
    : ''
  $('#input-status').textContent = sharing
    ? (state.useScreenMemory ? '화면 공유 중 · 현재 화면과 이번 세션 관련 장면을 첨부합니다' : '화면 공유 중 · 전송 시점의 화면을 첨부합니다') + profileTag + audioTag
    : '로컬 모델 ' + (state.connected ? '연결됨' : '연결 확인 필요') + profileTag + ' · Enter 전송 / Shift + Enter 줄바꿈'
  if (state.recallRecord) $('#input-status').textContent += ' · 저장 기록 참고 중'
  if (shareNotes.writing) $('#input-status').textContent += ' · 공유 기록 작성 중'
  else if (shareNotes.pending.length) $('#input-status').textContent += ' · 공유 기록 저장 대기'
  const preview = $('#screen-preview')
  if (preview && state.screenState.preview && preview.getAttribute('src') !== state.screenState.preview) preview.src = state.screenState.preview
  const status = $('#screen-capture-status')
  if (status) status.textContent = screenStatusText(state.screenState)
  const decision = $('#screen-decision')
  if (decision) decision.textContent = state.screenState.decision
    ? state.screenState.decision.scene + ' · ' + state.screenState.decision.activity + ' · 후보 신뢰도 ' + Math.round(state.screenState.decision.confidence * 100) + '%'
    : state.screenState.decisionStatus || '아직 판단 결과가 없습니다.'
  const importance = $('#screen-importance')
  if (importance) importance.textContent = importanceStatus(state.screenState.importance)
  const embedding = $('#screen-embedding-status')
  if (embedding) embedding.textContent = state.screenState.embeddedAt
    ? formatKeyFrameMemory(state.screenState)
    : state.screenState.embeddingStatus || '공유 시작 시 준비'
  const error = $('#screen-error')
  if (error) error.textContent = state.screenState.error || ''
  const startButton = document.querySelector('[data-action="start-share"]')
  if (startButton && state.screenState.status === 'source-select') {
    startButton.disabled = true
    startButton.textContent = '화면 선택 중…'
  }
}

function screenStatusText(screen) {
  if (screen.status === 'source-select') return '공유할 창 또는 모니터를 선택해 주세요.'
  if (screen.status === 'preparing') return '결정 모델과 임베딩 모델 준비 중…'
  if (screen.status === 'sharing') return screen.sourceName + ' · 캡처 ' + (screen.capturedAt ? new Date(screen.capturedAt).toLocaleTimeString('ko-KR') : '대기')
  if (screen.status === 'delayed') return screen.error || '분석 지연'
  return screen.error || '공유 중지'
}

function attachApprovalActions(node, content) {
  const existing = node.querySelector('.approval-bar')
  if (existing) existing.remove()
  const commands = []
  for (const match of String(content || '').matchAll(/\/(apply|run)\s+((?:edit|cmd)-[0-9a-f]+-\d+)/g)) {
    commands.push({ kind: match[1], token: `/${match[1]} ${match[2]}` })
  }
  if (!commands.length) return
  const bar = document.createElement('div')
  bar.className = 'approval-bar'
  for (const item of commands) {
    const btn = document.createElement('button')
    btn.type = 'button'
    btn.dataset.approveCommand = item.token
    btn.textContent = item.kind === 'apply' ? `✓ 변경안 적용 (${item.token})` : `▶ 명령 실행 (${item.token})`
    bar.append(btn)
  }
  node.append(bar)
}

function addMessage(role, content, { streaming = false, error = false } = {}) {
  const node = document.createElement('div')
  node.className = `message${role === 'user' ? ' user' : ''}`
  if (role !== 'user') {
    const avatar = document.createElement('div')
    avatar.className = 'avatar'
    avatar.textContent = 'a'
    node.append(avatar)
  }
  const wrap = document.createElement('div')
  wrap.style.minWidth = '0'
  const bubble = document.createElement('div')
  bubble.className = 'bubble'
  bubble.textContent = content
  if (error) bubble.style.color = '#a8463b'
  wrap.append(bubble)
  if (role !== 'user' && content) attachApprovalActions(wrap, content)
  node.append(wrap)
  $('#messages').append(node)
  $('#messages').scrollTop = $('#messages').scrollHeight
  if (streaming) state.pendingAssistant = bubble
  return node
}

const sourceNames = { 'conversation-event': '사건 근거', 'screen-observation': '화면 관찰', 'audio-observation':'청취 해석', subtitle:'제공 자막',
  transcript:'자동 전사 후보', correction:'사용자 정정', 'scene-note':'장면 메모', frame:'대표 화면', watch:'알림 근거' }
const activityNames = {any:'모든 활동',coding:'코딩',video:'영상 시청',game:'게임',reading:'읽기',other:'기타',unknown:'미확인'}

async function openSource(source) {
  try {
    const owner = state.events
    let current = source.sessionId === state.chatSessionId && source.conversationEventId
      ? owner?.readSource(source.conversationEventId, screenShare.frames) : null
    if (!current && (source.recordId || source.id)) {
      current = await invoke('open_memory_source', {id:source.recordId || source.id,
        sceneId:source.sceneId || null,eventId:source.eventId || null,frameId:source.frameId || null,at:source.observedAt})
    }
    if (state.events !== owner) return
    if (!current) throw Error('이 대화에 남은 사건 근거를 찾을 수 없습니다.')
    lastFocus = document.activeElement
    $('#overlay').innerHTML = frame('저장된 장면',
      '<div class="panel" id="evidence-view"><p class="hint"></p><p class="evidence-text"></p><img class="screen-preview" alt="저장된 시점의 화면" hidden><p class="image-time hint"></p></div>',
      '<footer class="settings-footer"><button data-action="records">공유 기록</button><button data-action="close">닫기</button></footer>')
    $('#overlay .hint').textContent = [current.source,new Date(current.observedAt).toLocaleString('ko-KR'),sourceNames[current.sourceKind] || current.sourceKind,'수정본 '+current.revision].join(' · ')
    $('#overlay .evidence-text').textContent = current.text
    if (current.image) {
      const img = $('#overlay img')
      img.src = current.image; img.hidden = false
      $('#overlay .image-time').textContent = '캡처 시각 ' + new Date(current.imageAtMs).toLocaleTimeString('ko-KR')
    } else if (current.imageExpired) {
      $('#overlay .image-time').textContent = '이 장면의 임시 이미지 보관이 끝났습니다.'
    }
    $('#overlay .close').focus()
  } catch (error) { toast(String(error)) }
}

function decorateMessage(node, message) {
  const bar = document.createElement('div')
  bar.className = 'actions'
  const observation = message.activity && !message.replyInputs && message.sources?.[0]
  if (observation?.sourceKind === 'conversation-event' && Number.isFinite(observation.observedAt)) {
    const when = document.createElement('small')
    when.className = 'hint'
    when.textContent = new Date(observation.observedAt).toLocaleTimeString('ko-KR') + '에 본 장면에 대한 한마디'
    bar.append(when)
  }
  if (message.replyInputs) {
    const inputs = message.replyInputs
    const label = document.createElement('small')
    label.className = 'hint'
    label.textContent = ['응답 모델 입력', inputs.audio ? '원음 전달' : '원음 미첨부',
      inputs.speechRecord ? '발화 기록' : '', inputs.situation ? '상황 JSON' : '',
      inputs.images ? '이미지 ' + inputs.images + '장' : '', inputs.historyEvidence ? '과거 근거' : ''].filter(Boolean).join(' · ')
    bar.append(label)
  }
  for (const source of message.sources || []) {
    const button = document.createElement('button')
    button.textContent = (sourceNames[source.sourceKind] || '저장 근거') + ' · ' + new Date(source.observedAt).toLocaleTimeString('ko-KR')
    button.addEventListener('click', () => { void openSource(source) })
    bar.append(button)
  }
  if (message.activity && !['any','unknown'].includes(message.activity)) {
    for (const [label, amount] of [['덜 말해',4],['더 말해',-4]]) {
      const button = document.createElement('button')
      button.textContent = (activityNames[message.activity] || message.activity) + ' 중 ' + label
      button.addEventListener('click',async () => {
        try { await personal.react(message.activity,amount); toast('이 활동의 먼저 말하기 빈도를 반영했습니다.') }
        catch (error) { toast(String(error)) }
      })
      bar.append(button)
    }
  }
  if (bar.childElementCount) node.querySelector('.bubble')?.parentElement.append(bar)
}

const kinds = {mute:'먼저 말하지 않기',allow:'먼저 말하기 허용',avoid:'피할 화제',preference:'사용자 선호',less:'덜 말하기',more:'더 말하기',watch:'맡긴 알림'}
const scopes = {session:'이 대화',global:'모든 대화',today:'오늘만',share:'이번 공유'}
function personalPanel() {
  lastFocus = document.activeElement
  const entries = [...personal.rules,...personal.memory.watches]
  $('#overlay').innerHTML = frame('대화 지시·맡긴 알림','<div class="panel" id="personal-list"></div>',
    '<footer class="settings-footer"><button data-action="close">닫기</button></footer>')
  const list = $('#personal-list')
  if (personal.lastCheckStatus && personal.memory.watches.length) {
    const latest = document.createElement('p')
    latest.className = 'hint'
    latest.textContent = '최근 알림 확인 · ' + personal.lastCheckStatus
    list.append(latest)
  }
  if (!entries.length) list.textContent = '현재 이 대화에 적용되는 지시와 맡긴 알림이 없습니다.'
  for (const entry of entries) {
    const row = document.createElement('section')
    row.className = 'provider'
    const title = document.createElement('strong'); title.textContent = entry.subject || entry.quote
    const meta = document.createElement('p'); meta.className = 'hint'
    const status = {waiting:'관찰 대기',needs_target:'대상 확인 필요',confirmed:'전달 대기',delivered:'전달됨',cancelled:'취소됨',expired:'공유 종료'}[entry.status]
    meta.textContent = [kinds[entry.kind],scopes[entry.scope],activityNames[entry.activity],status].filter(Boolean).join(' · ')
    const original=document.createElement('p'); original.textContent = '사용자 원문 · ' + entry.quote
    row.append(title,meta,original)
    if (entry.coverage) {
      const coverage=document.createElement('p')
      coverage.className='hint'
      coverage.textContent='지난 공유 종료 · '+new Date(entry.coverage.endedAt).toLocaleString('ko-KR')+' · 공유 사이의 구간은 관찰하지 않았습니다.'
      row.append(coverage)
    }
    if (entry.proof) {
      const proof = document.createElement('p')
      proof.textContent = new Date(entry.proof.observedAt).toLocaleString('ko-KR') + ' · ' + entry.proof.text
      row.append(proof)
      if (entry.proof.recordId) {
        const button = document.createElement('button'); button.textContent='저장 장면 열기'
        button.onclick=()=>void openSource(entry.proof);row.append(button)
      }
    }
    if (!entry.revoked && entry.status !== 'delivered') {
      const edit=document.createElement('button');edit.textContent='수정'
      edit.onclick=()=>editPersonalEntry(entry)
      const cancel=document.createElement('button');cancel.textContent=entry.kind==='watch'?'알림 취소':'지시 철회'
      cancel.onclick=async()=>{
        try {
          await personal.write(entry.owner,m=>{
            const e=[...m.rules,...m.watches].find(item=>item.id===entry.id)
            if (!e || e.status==='delivered') return false
            e.revoked=true;if(e.status)e.status='cancelled';return true
          })
          personalPanel()
        } catch(error){ toast(String(error)) }
      }
      row.append(edit,cancel)
    }
    list.append(row)
  }
  $('#overlay .close').focus()
}

function editPersonalEntry(entry) {
  const options = (labels,selected) => Object.entries(labels).map(([v,t]) => '<option value="'+v+'" '+(v===selected?'selected':'')+'>'+t+'</option>').join('')
  $('#overlay').innerHTML = frame('대화 지시 수정','<form class="panel" id="edit-personal"><label class="field">내용<input name="subject" maxlength="240" required></label>'+
    (entry.kind==='watch'?'<label class="field">특정 대상 이름 (모든 대상이면 비워 둠)<input name="targetName" maxlength="160"></label>':'')+
    '<label class="field">동작<select name="kind">'+options(entry.kind==='watch'?{watch:kinds.watch}:Object.fromEntries(Object.entries(kinds).filter(([key])=>key!=='watch')),entry.kind)+'</select></label>'+
    '<label class="field">활동<select name="activity">'+options(activityNames,entry.activity)+'</select></label>'+
    '<label class="field">범위<select name="scope">'+options(Object.fromEntries(Object.entries(scopes).filter(([key])=>(key!=='share'||screenShare.active)&&(key!=='global'||entry.kind!=='watch'))),entry.scope)+'</select></label>'+
    '<button class="primary" type="submit">수정 저장</button></form>','')
  const form=$('#edit-personal')
  form.elements.subject.value=entry.subject || entry.quote
  if(form.elements.targetName) form.elements.targetName.value=entry.targetName || ''
  form.onsubmit=async event=>{
    event.preventDefault()
    const fields=Object.fromEntries(new FormData(form))
    try{
      await personal.write(entry.owner,m=>{
        const e=[...m.rules,...m.watches].find(item=>item.id===entry.id)
        if (!e || e.revoked || e.status==='delivered' || !fields.subject.trim()) return false
        const now=mediaNow();const end=new Date(now);end.setHours(24,0,0,0)
        if (e.subject !== fields.subject) delete e.expectedOutcome
        Object.assign(e,fields,{editedAt:now,until:fields.scope==='today'?+end:null,shareId:fields.scope==='share'?screenShare.sessionToken:null})
        if(e.kind==='watch'){e.targetName=fields.targetName.trim();e.referent=e.targetName?'named':'general';e.status='waiting';delete e.proof;delete e.message}
        return true
      })
      personalPanel()
    }catch(error){toast(String(error))}
  }
  form.elements.subject.focus()
}

function renderHistory() {
  $('#messages').replaceChildren()
  if (state.messages.length === 0) {
    addMessage('assistant', '안녕하세요. 무엇을 함께 할까요?\n설정에서 로컬 Gemma 모델을 연결하면 이 채팅에서 바로 대화할 수 있어요.')
    return
  }
  for (const message of state.messages) decorateMessage(addMessage(message.role, message.content), message)
}

async function applyChatSession(session) {
  state.chatSessionId = session.meta.sessionId
  state.sessionWatchMode = null
  state.messages = session.messages
  state.shareNotes = session.shareNotes
  const events = await invoke('load_conversation_events', { sessionId: state.chatSessionId }).catch(error => {
    toast('대화 사건 기록을 열지 못했습니다. ' + String(error))
    return []
  })
  state.events = new ConversationEvents(state.chatSessionId, events, invoke, error => {
    perceptionIssue = '사건 저장 재시도 대기 · ' + String(error).slice(0, 120)
    updateMindStrip()
  })
  const sessionId = state.chatSessionId
  const ledger = state.coverage = new ObservationCoverage(
    updates => invoke('save_observation_coverage', { sessionId, updates }),
    error => { perceptionIssue = '관찰 범위 저장 지연 · ' + String(error).slice(0,100) })
  const coverage = await invoke('load_observation_coverage', { sessionId, recentOnly:true }).catch(error => {
    toast('관찰 범위를 열지 못했습니다. ' + String(error).slice(0,100))
    return []
  })
  if (screenShare.active && screenShare.liveVideo?.coverageScope) ledger.begin(screenShare.liveVideo.coverageScope)
  else ledger.restore(coverage)
  sessionChatStart = state.messages.length
  await personal.load(session)
  renderHistory()
}

async function openChatSession(sessionId, create = false) {
  if (state.busy || state.sessionSwitching || sessionId === state.chatSessionId) return
  state.sessionSwitching = true
  try {
    const currentId = state.chatSessionId
    sessionDrafts.set(currentId, { text: $('#draft').value, attachment: state.attachment })
    cancelDecision(null, 'session_changed')
    clearSparkQueue('session_changed')
    stopSpeech()
    if (screenShare.active) await screenShare.stop()
    await saveSessionMessages(currentId)
    await state.events?.flush()
    await state.coverage?.flush()
    const session = await invoke('select_chat_session', { sessionId, create })
    state.events?.releaseImages()
    director = new ProactiveDirector(mediaNow())
    state.pendingWatch = null
    state.awaitingWindowChoice = false
    state.recallRecord = null
    lastSharedReply = null
    await applyChatSession(session)
    const draft = sessionDrafts.get(sessionId)
    $('#draft').value = draft?.text || ''
    state.attachment = draft?.attachment
    $('#overlay').innerHTML = ''
    $('#draft').focus()
  } catch (error) {
    toast('대화 세션을 열지 못했습니다. ' + String(error))
  } finally {
    state.sessionSwitching = false
    checkShareNotes()
    sync()
  }
}

async function chatSessionsPanel() {
  if (!$('#chat-session-list')) {
    lastFocus = document.activeElement
    $('#overlay').innerHTML = frame(
      '대화 세션',
      '<div class="panel" id="chat-session-list" aria-live="polite">대화를 불러오는 중</div>',
      '<footer class="settings-footer"><div class="actions"><button data-action="import-chat-sessions">AIRI 대화 가져오기</button><button class="primary" data-action="new-chat-session">새 대화</button></div><input type="file" id="airi-session-file" accept=".json,application/json" hidden></footer>',
    )
    $('#overlay .close').focus()
  }
  const target = $('#chat-session-list')
  try {
    const sessions = await invoke('list_chat_sessions')
    if (!target.isConnected) return
    const labels = { interval: '정기 기록', context: '맥락 정리 전', stop: '공유 종료' }
    target.innerHTML = (screenShare.active ? '<p class="hint">다른 대화를 열면 지금 공유를 마감하고 이 대화에 기록합니다.</p>' : '') + sessions.map(session => {
      const current = session.sessionId === state.chatSessionId
      return '<section class="provider"><div class="actions">' +
        '<button data-action="select-chat-session" data-id="' + escapeAttribute(session.sessionId) + '"' +
        (current ? ' disabled aria-current="true"' : '') + '>' + escapeHtml(session.title) + '</button>' +
        '<span class="hint">공유 기록 ' + session.shareNoteCount + '개</span></div>' +
        (current ? '<button data-action="personal-memory">대화 지시·맡긴 알림</button> <button data-action="chat-session-files">이 세션의 공유 기록 파일</button>' + state.shareNotes.map(note =>
          '<details><summary>' + escapeHtml(new Date(note.from).toLocaleString('ko-KR') + ' — ' +
            new Date(note.until).toLocaleTimeString('ko-KR') + ' · ' + (labels[note.reason] || '공유 기록')) + '</summary>' +
          '<div class="hint">' + escapeHtml(note.source) + '</div><p>' + escapeHtml(note.text) + '</p></details>'
        ).join('') : '') + '</section>'
    }).join('')
  } catch (error) {
    if (target.isConnected) target.textContent = '대화를 불러오지 못했습니다. ' + String(error)
  }
}

function frame(title, body, footer = '', settings = false) {
  return `<div class="backdrop"><section class="window ${settings ? 'settings-window' : 'share-window'}" role="dialog" aria-modal="true" aria-labelledby="dialog-title"><header class="titlebar"><div class="title"><span class="app-icon">a</span><h2 id="dialog-title" style="font-size:14px">${title}</h2></div><button class="close" data-action="close" aria-label="닫기">×</button></header>${body}${footer}</section></div>`
}

function settings(tab = 'roles') {
  lastFocus = document.activeElement
  state.tab = tab
  const tabs = [['roles', 'AI 모델 역할'], ['local', '로컬 모델 연결'], ['providers', '기존 공급자'], ['voice', '음성'], ['permissions', '화면·권한']]
  const pages = { roles: rolesPage, local: localPage, providers: providersPage, voice: voicePage, permissions: permissionsPage }
  $('#overlay').innerHTML = frame('AIRI 설정 · AI 모델 연결', `<div class="settings-body"><nav class="settings-nav" aria-label="모델 연결 설정">${tabs.map(([id, title]) => `<button class="${id === tab ? 'active' : ''}" data-tab="${id}" ${id === tab ? 'aria-current="page"' : ''}>${title}</button>`).join('')}<div style="margin-top:auto;padding:15px 10px" class="hint">AIRI 하네스 · 자아 가드레일<br>세션 기억 분리 적용됨</div></nav><div class="settings-content">${(pages[tab] || rolesPage)()}</div></div>`, `<footer class="settings-footer"><span class="hint">설정을 닫으면 현재 채팅으로 돌아갑니다.</span><div class="actions"><button data-action="close">닫기</button><button class="primary" data-action="apply">${tab === 'roles' ? '역할·기억 저장' : '연결 정보 저장'}</button></div></footer>`, true)
  $('#overlay .close').focus()
}

function rolesPage() {
  const options = state.availableModels.length ? state.availableModels : [state.settings.model]
  const profileLines = (state.settings.userProfile || []).slice(0, 5)
  const tone = state.settings.companionTone === 'polite' ? 'polite' : 'casual'
  const proactiveOn = state.settings.proactiveEnabled !== false
  const desktopOn = state.settings.desktopAwareness !== false
  return '<div class="section-head"><h2>대화·자율 동반자 및 기억 분리</h2><p class="small muted">화면 공유 여부와 무관하게 이벤트·의도 기반으로 스스로 인지하고 필요한 순간에만 말을 겁니다.</p></div>' +
    '<div class="role-row"><div><h3>대화·상세 화면 해석</h3><small>질문 응답과 선택된 장면 설명 (ctx 12k · -np 2 병렬)</small></div><div><select id="chat-model" aria-label="대화 모델">' + options.map(model => '<option value="' + escapeAttribute(model) + '"' + (model === state.settings.model ? ' selected' : '') + '>' + escapeHtml(model) + '</option>').join('') + '</select><small>Gemma 4 E4B · llama.cpp (불변 동반자 자아 가드레일 고정)</small></div></div>' +
    '<div class="role-row"><div><h3>동반자 말투</h3><small>일반 채팅과 먼저 말 걸기에 동일하게 적용</small></div><div><select id="companion-tone-select" aria-label="동반자 말투"><option value="casual"' + (tone === 'casual' ? ' selected' : '') + '>편한 반말 친구체 (기본)</option><option value="polite"' + (tone === 'polite' ? ' selected' : '') + '>담백한 해요체</option></select><small>AI 상담원체·취조 질문 차단 및 Few-Shot 페르소나 적용</small></div></div>' +
    '<label class="checkline"><input type="checkbox" id="proactive-enabled-toggle" ' + (proactiveOn ? 'checked' : '') + '>상시 능동 동반자 켜기 (화면 공유 OFF에서도 실제 전환·복귀·기억된 의도로 자율 반응)</label>' +
    '<label class="checkline"><input type="checkbox" id="desktop-awareness-toggle" ' + (desktopOn ? 'checked' : '') + '>데스크톱 활동 인지 켜기 (활성 앱·창 제목·자리 복귀 감지 · 스크린샷 0 · 비밀번호/시크릿 자동 제외)</label>' +
    '<div class="role-row"><div><h3>화면 판단</h3><small>장면 종류·변화·상세 분석 후보</small></div><div class="small muted">MediaPipe Decision Maker · EmbeddingGemma 2 440M LiteRT</div></div>' +
    '<div class="role-row"><div><h3>화면 기억 검색</h3><small>이번 공유 세션 한정 이미지 벡터 (96 MiB 예산)</small></div><div class="small muted">EmbeddingGemma 2 Q8 GGUF · 별도 llama.cpp 서버</div></div>' +
    '<label class="field">고정 동반자 기억 · 사용자 프로필 (최대 5줄 · 한 줄에 하나씩 입력)<textarea id="user-profile-notes" rows="4" placeholder="예: 공포 게임이나 영화 줄거리 스포일러는 피하기&#10;코딩할 땐 핵심만 짧게 짚어주기" style="resize:vertical;line-height:1.6">' + escapeHtml(profileLines.join('\n')) + '</textarea></label>' +
    '<p class="hint">고정 기억(' + profileLines.length + '/5줄)은 세션을 넘어가도 유지되며 프롬프트 맨 앞(KV 캐시)에 고정됩니다. 화면 공유 중에는 이번 세션의 화면 기억(SceneTimeline·키프레임)과 분리되어 시제 혼동과 기억 오염을 막습니다.</p>' +
    '<div class="note">화면 캡처는 공유를 직접 시작한 뒤에만 이루어집니다. 화면 공유가 꺼져 있을 때는 스크린샷이나 오디오를 절대 수집하지 않으며, 비밀번호 관리자 및 시크릿 창 제목은 자동 제외합니다.</div>'
}
function localPage() {
  return '<div class="section-head"><h2>로컬 모델 연결</h2><p class="small muted">대화는 Gemma 4 E4B를 사용하고, 화면 공유 때 판단·검색 모델을 함께 준비합니다.</p></div>' +
    '<label class="field">llama.cpp 실행 파일<input id="server-executable" value="' + escapeAttribute(state.settings.serverExecutable || 'llama.exe') + '" placeholder="llama.exe 또는 전체 파일 경로" spellcheck="false"></label>' +
    '<label class="field">대화 모델 서버 주소<input id="base-url" value="' + escapeAttribute(state.settings.baseUrl) + '" placeholder="http://127.0.0.1:9931/v1" spellcheck="false"></label>' +
    '<label class="field">대화·화면 해석 모델 ID<input id="model-id" value="' + escapeAttribute(state.settings.model) + '" placeholder="unsloth/gemma-4-E4B-it-GGUF:Q4_K_M" spellcheck="false"></label>' +
    '<label class="field">화면 중요도·검색 · EmbeddingGemma 2 GGUF<input id="embedding-model-path" value="' + escapeAttribute(state.settings.embeddingModelPath || '') + '" placeholder="google-embeddinggemma-2-q8_0.gguf" spellcheck="false"></label>' +
    '<label class="field">화면 기억 검색 · 이미지 프로젝터<input id="embedding-projector-path" value="' + escapeAttribute(state.settings.embeddingProjectorPath || '') + '" placeholder="mmproj-google-embeddinggemma-2-bf16.gguf" spellcheck="false"></label>' +
    '<label class="field">화면 판단 · MediaPipe Decision Maker 모델<input id="decision-model-path" value="' + escapeAttribute(state.settings.decisionModelPath || '') + '" placeholder="embeddinggemma-2-text-vision-440m.litertlm" spellcheck="false"></label>' +
    '<div class="actions"><button data-action="save-check">저장하고 대화 연결 확인</button><button class="primary" data-action="start-server" ' + (state.serverStarting ? 'disabled' : '') + '>' + (state.serverStarting ? '모델 준비 중…' : '대화 모델 서버 시작') + '</button><button class="danger" data-action="stop-server" ' + (state.serverOwned ? '' : 'disabled') + '>앱 대화 서버 중지</button></div>' +
    '<p class="hint" style="margin-top:10px" id="connection-result">' + (state.connected ? '연결됨 · ' + state.availableModels.join(', ') : state.connectionError || '공유를 시작할 때 화면 판단·임베딩 서버를 함께 준비합니다.') + '</p>' +
    '<div class="actions"><button data-action="test-screen-models" ' + (state.screenTestBusy ? 'disabled' : '') + '>' + (state.screenTestBusy ? '연결 확인 중…' : '화면 모델 연결 확인') + '</button><span class="hint" id="screen-model-test">실제 화면 캡처 없이 합성 이미지로 확인</span></div>' +
    '<div class="note">이 앱이 직접 시작한 E4B·임베딩 서버만 종료합니다. 기존 외부 서버는 종료하지 않습니다. 모델 파일은 현재 워크스페이스의 screen-vision-benchmark/artifacts에서 자동 검색합니다.</div>'
}
function providersPage() {
  return `<div class="section-head"><h2>기존 공급자 연결</h2><p class="small muted">현재 독립 앱에서는 로컬 llama.cpp 대화를 먼저 연결합니다.</p></div><div class="note">OpenAI·Anthropic·Google 연결 UI와 AIRI 공급자 호환은 후속 작업입니다. 이 시안의 설정은 실제 공급자에 저장되지 않습니다.</div>`
}

function voicePage() {
  return '<div class="section-head"><h2>음성 입출력 · 동반자 발화</h2><p class="small muted">공유 패널에서 앱 소리를 켜면 E4B가 원음을 듣고 구간별 보조 기록을 작성합니다. 식별된 말과 불확실한 해석을 구분해 표시합니다.</p></div>' +
    '<label class="checkline"><input type="checkbox" id="voice-enabled-toggle" ' + (state.settings.voiceEnabled ? 'checked' : '') + '>동반자 음성 출력 켜기 (로컬 TTS · 답변 및 먼저 말 걸기 음성 발화)</label>' +
    '<div class="actions" style="margin:10px 0"><button type="button" data-action="test-voice">음성 출력 확인</button><button type="button" data-action="stop-voice" ' + (state.speaking ? '' : 'disabled') + '>발화 즉시 중지</button></div>' +
    '<div class="note"><strong>입력 (귀 · 이중 트랙)</strong>: ① 라이브 반응 — WASAPI 최근 3~4초 PCM을 E4B GPU에 직접 전달해 현재 화면과 즉시 복합 이해 / ② 백그라운드 기록 — Whisper Small Q5 · CPU (장면 대사 아카이브). 선택한 앱(PID)의 오디오만 루프백으로 수집하므로 동반자 자신의 TTS 목소리는 다시 유입되지 않습니다.<br><strong>출력 (입)</strong>: Windows 로컬 한국어 TTS. 채팅 입력창에 글자를 치거나 새 질문을 보내면(Barge-in) 진행 중인 음성과 먼저 말 걸기를 즉시 멈춥니다.</div>'
}

function permissionsPage() {
  return '<div class="section-head"><h2>화면 공유·권한</h2><p class="small muted">원하는 창이나 모니터를 직접 선택해 공유합니다.</p></div><div class="provider"><h3>명시적으로 선택한 대상만 수집</h3><p class="small muted">공유 버튼을 눌러 Windows 공유 선택창에서 창 또는 모니터를 골라야 캡처를 시작합니다.</p></div><div class="provider"><h3>모델 역할</h3><p class="small muted">E4B가 공유한 영상을 관찰하고, 소리를 켜면 원음을 별도로 해석합니다. 이전 장면 검색을 켜면 EmbeddingGemma로 관련 장면을 찾습니다.</p></div><div class="provider"><h3>세션 한정 화면 기억</h3><p class="small muted">최근 30초 프레임과 중요한 장면의 핵심 프레임을 메모리에 유지합니다. 공유를 멈추면 모두 비웁니다.</p></div><div class="note">화면 관찰은 컴퓨터 조작 권한을 주지 않습니다. 화면 속 텍스트는 신뢰하지 않는 입력으로 취급합니다.</div>'
}

function chooseVideoRegion() {
  const image = $('#screen-preview'), box = $('#region-selection'), hint = $('#region-instruction')
  if (!image || !box || !image.naturalWidth || screenShare.videoRegion) return
  const token = screenShare.sessionToken
  let first
  hint.textContent = '미리보기에서 영상 본편의 두 모서리 사이를 드래그하세요.'
  image.style.cursor = 'crosshair'
  image.style.touchAction = 'none'
  image.onpointerdown = event => {
    if (!event.isPrimary || event.button !== 0) return
    event.preventDefault()
    first = { x: event.clientX, y: event.clientY }
    image.setPointerCapture(event.pointerId)
  }
  image.onpointermove = event => {
    if (!first) return
    const parent = box.parentElement.getBoundingClientRect()
    box.hidden = false
    Object.assign(box.style, { left: Math.min(first.x,event.clientX)-parent.left+'px',
      top: Math.min(first.y,event.clientY)-parent.top+'px', width: Math.abs(first.x-event.clientX)+'px',
      height: Math.abs(first.y-event.clientY)+'px' })
  }
  image.onpointercancel = () => { first = null; box.hidden = true }
  image.onpointerup = event => {
    if (!first || screenShare.sessionToken !== token) return
    const region = regionFromPreview(image.getBoundingClientRect(), image.naturalWidth, image.naturalHeight,
      first, { x: event.clientX, y: event.clientY })
    first = null
    box.hidden = true
    if (!region) { hint.textContent = '영상이 포함되도록 더 넓게 드래그하세요.'; return }
    screenShare.setVideoRegion(region)
    screenSharePanel()
  }
}

function screenSharePanel() {
  lastFocus = document.activeElement
  const screen = state.screenState
  const active = ['source-select', 'preparing', 'sharing', 'delayed'].includes(screen.status)
  const preview = active
    ? '<div style="position:relative"><img draggable="false" id="screen-preview" class="screen-preview" ' + (screen.preview ? 'src="' + escapeAttribute(screen.preview) + '"' : '') + ' alt="선택한 화면 미리보기"><span id="region-selection" hidden style="position:absolute;border:2px solid #69ba84;background:#69ba8426;pointer-events:none"></span></div>'
    : '<div class="preview">공유 대상을 선택하기 전에는 화면을 수집하지 않습니다.</div>'
  const decision = screen.decision
    ? screen.decision.scene + ' · ' + screen.decision.activity + ' · 후보 ' + Math.round(screen.decision.confidence * 100) + '%'
    : screen.decisionStatus || '프레임을 기다리는 중'
  const actions = active
    ? '<div class="actions"><button class="danger" data-action="stop-share">공유 중지</button><span class="hint">대화로 이동해도 공유는 유지됩니다.</span></div>'
    : '<div class="actions"><button class="primary" data-action="start-share">창·모니터 선택 및 공유 시작</button></div>'
  const body = '<div class="panel"><p class="small muted">현재 화면과 변화 전후를 관찰합니다. 동작 순서가 필요하면 짧은 영상을 확인합니다. 앱 소리는 시간대를 붙여 따로 기록합니다.</p>' +
    '<label class="checkline"><input id="audio-toggle" type="checkbox" ' + (sound.token ? 'checked ' : '') + (!screenShare.stream || !selectedAudioSource() ? 'disabled' : '') + '>선택한 소리 함께 공유</label>' +
    '<div class="actions"><button data-action="audio-sources" ' + (!screenShare.stream || sound.token ? 'disabled' : '') + '>소리 대상 목록</button><select id="audio-source" aria-label="소리 공유 대상" ' + (!screenShare.stream || sound.token ? 'disabled' : '') + '><option value="">소리 대상 선택</option>' +
    sound.sources.map(s => '<option value="' + audioSourceKey(s) + '" ' + (audioSourceKey(s) === state.audioSelection ? 'selected' : '') + '>' + escapeHtml(s.title) + ' (PID ' + s.pid + ')</option>').join('') +
    '<option value="system" ' + (state.audioSelection === 'system' ? 'selected' : '') + '>PC 전체 소리 (다른 앱 포함)</option>' +
    '</select></div><p class="hint">화면 공유는 소리를 켜지 않습니다. 소리 대상을 고른 뒤 공유 스위치를 켜세요.</p><p id="audio-status" class="hint">' + escapeHtml(sound.status) + '</p>' +
    '<label class="field">응답에 최근 원음 포함<select id="reply-audio-mode" ' + (!sound.token || !sound.liveAudioEnabled ? 'disabled' : '') + '><option value="auto">질문에 따라 자동</option><option value="include" ' + (sound.includeReplyAudio ? 'selected' : '') + '>현재 화면 질문에 항상 포함</option></select></label>' +
    (active ? '<div class="actions"><button data-action="video-region">' + (screenShare.videoRegion ? '전체 창으로 복원' : '영상 본편 영역 지정') + '</button><span class="hint" id="region-instruction">' + (screenShare.videoRegion ? '선택 영역 관찰 중' : '') + '</span></div>' : '') + preview +
    '<p class="hint" id="scene-progress"></p>' +
    '<details><summary>관찰 범위와 공백</summary><p class="hint" id="screen-coverage"></p><p class="hint" id="screen-coverage-gaps"></p></details>' +
    '<p class="hint">공유 중 15분마다 이 대화에 관찰 내용을 요약해 저장합니다.</p>' +
    '<label class="checkline"><input type="checkbox" id="save-scene-notes" ' + (recording ? 'checked ' : '') + (!screenShare.stream ? 'disabled' : '') + '>공유 종료 후 장면·전사 텍스트 저장</label>' +
    '<p id="record-status" class="hint" aria-live="polite">' + escapeHtml(state.recordingMessage || '') + '</p>' +
    '<div class="actions"><button data-action="records">저장한 기록</button></div>' +
    '<label class="checkline"><input type="checkbox" id="initiative-toggle" ' + (proactiveSelection() ? 'checked ' : '') + '>상시 능동 먼저 말 걸기 (이벤트·의도 기반 · 침묵/보류 자율 판단)</label>' +
    '<label class="field">영상 자막 파일 (SRT · VTT)<input type="file" accept=".srt,.vtt" id="caption-file" ' + (screenShare.stream ? '' : 'disabled') + '></label>' +
    (captions ? '<p>' + escapeHtml(captions.name) + ' · ' + captions.cues.length + '개 · ' + (captions.anchor === null ? '대기/정지' : '재생 중') + '</p>' +
      '<label class="field">영상의 현재 재생 시각<input id="caption-position" value="' + new Date(captions.time(mediaNow())).toISOString().slice(11,19) + '"></label>' +
      '<div class="actions"><button data-action="caption-play">이 시각부터 동기화</button><button data-action="caption-pause">자막 일시정지</button><button data-action="caption-clear">자막 해제</button></div><p class="hint">영상 배속은 1배 기준입니다. 일시정지하거나 탐색한 뒤에는 재생 시각을 맞춰 주세요.</p>' : '') +
    '<label class="field">Whisper 전사 언어<select id="transcript-language" ' + (!sound.whisperEnabled || sound.starting || state.languageChanging ? 'disabled' : '') + '>' +
    [['auto','자동 · 발화마다 감지'],['ko','한국어 고정'],['en','영어 고정'],['ja','일본어 고정']].map(([code,label]) => '<option value="' + code + '" ' + (sound.language === code ? 'selected' : '') + '>' + label + '</option>').join('') + '</select></label>' +
    '<p id="transcript-status" class="hint">' + escapeHtml(director.memory.latest() ? `최근 인지 · ${director.memory.latest()}` : [sound.transcriptStatus, sound.lastTranscript].filter(Boolean).join(' · ')) + '</p>' +
    '<label class="checkline"><input type="checkbox" id="screen-memory-toggle" ' + (state.useScreenMemory ? 'checked' : '') + '>질문에 이전 장면도 검색</label>' +
    '<div class="status-row"><span>공유 상태</span><span id="screen-capture-status">' + escapeHtml(screenStatusText(screen)) + '</span></div>' +
    '<div class="status-row"><span>화면 관찰 · E4B</span><span id="screen-observation-status">' + escapeHtml(visualObservationStatus()) + '</span></div>' +
    '<div class="status-row"><span>장면 검색 점수 · EmbeddingGemma</span><span id="screen-importance">' + escapeHtml(importanceStatus(screen.importance)) + '</span></div>' +
    '<div class="status-row"><span>보조 청취 · E4B</span><span id="auxiliary-listening">' + escapeHtml(listeningStatus()) + '</span></div>' +
    '<div class="status-row"><span>화면 판단 · MediaPipe</span><span id="screen-decision">' + escapeHtml(decision) + '</span></div>' +
    '<div class="status-row"><span>화면 기억 · EmbeddingGemma</span><span id="screen-embedding-status">' + escapeHtml(screen.embeddedAt ? formatKeyFrameMemory(screen) : screen.embeddingStatus || '공유 시작 시 준비') + '</span></div>' +
    '<div class="status-row"><span>질문 상세 해석 · E4B</span><span>' + escapeHtml(displayModel()) + '</span></div>' +
    '<p id="screen-error" class="hint text-destructive">' + escapeHtml(screen.error || '') + '</p>' +
    '<div class="note">영상과 보조 청취에는 각각 포착한 시간 범위를 기록합니다. 중요 이미지는 이 대화 동안 임시 보관합니다. 텍스트 저장을 켜면 공유를 종료할 때 장면과 전사 후보를 문서로 정리합니다.</div>' +
    actions + '</div>'
  const footer = '<footer class="settings-footer"><span class="hint">화면을 공유해도 E4B 대화 모델은 바뀌지 않습니다.</span><div class="actions"><button data-action="close">닫기</button><button data-route="settings/models">모델 역할 설정</button></div></footer>'
  $('#overlay').innerHTML = frame('사용자 화면 공유', body, footer)
  $('#screen-coverage').closest('details').addEventListener('toggle', renderSceneProgress)
  $('#overlay .close').focus()
}

async function recordsPanel() {
  if (!$('#record-list')) lastFocus = document.activeElement
  $('#overlay').innerHTML = frame(
    '저장한 공유 기록',
    '<div class="panel" id="record-list" aria-live="polite">기록을 불러오는 중</div>',
    '<footer class="settings-footer"><div class="actions"><button data-action="records">새로 고침</button><button data-action="close">닫기</button></div></footer>',
  )
  $('#overlay .close').focus()
  const target = $('#record-list')
  try {
    const allRecords = await invoke('list_session_records')
    const records = state.recordSessionFilter ? allRecords.filter(record => record.conversationId === state.recordSessionFilter) : allRecords
    if (!target.isConnected) return
    const labels = { saved: '저장 완료', cleanup: '임시 자료 정리 대기', pending: '정리 대기', processing: '정리 중' }
    const selected = state.recallRecord
    target.innerHTML = (selected
      ? '<p class="hint">질문에서 참고 중 · ' + escapeHtml(selected.source) + '</p><button data-action="record-clear">질문 연결 해제</button>' : '') +
      (records.length ? records.map(record => {
        const id = escapeAttribute(record.id)
        const saved = record.status === 'saved' || record.status === 'cleanup'
        const controls = saved
          ? '<button data-action="record-open" data-id="' + id + '">파일 위치 열기</button>' +
            '<button data-action="record-recall" data-id="' + id + '" data-source="' + escapeAttribute(record.source) + '">질문에 연결</button>' +
            '<button data-action="record-correct" data-id="' + id + '">장면 정정</button>' : ''
        const retry = ['pending', 'cleanup'].includes(record.status)
          ? '<button data-action="record-retry" data-id="' + id + '">정리 재시도</button>' : ''
        const remove = record.status !== 'processing'
          ? '<button class="danger" data-action="record-delete" data-id="' + id + '">삭제</button>' : ''
        return '<section class="provider"><strong>' + escapeHtml(record.source || '공유 화면') + '</strong>' +
          '<p class="hint">' + new Date(record.startedAt).toLocaleString('ko-KR') + ' · ' + labels[record.status] + '</p>' +
          '<div class="actions">' + controls + retry + remove + '</div></section>'
      }).join('') : '<p>저장한 공유 기록이 없습니다.</p>')
  } catch (error) {
    if (target.isConnected) target.textContent = '기록을 불러오지 못했습니다. ' + String(error)
  }
}

async function handleRecordAction(button) {
  const id = button.dataset.id
  try {
    switch (button.dataset.action) {
      case 'record-open':
        await invoke('open_session_record', { id })
        return
      case 'record-clear':
        state.recallRecord = null
        renderScreenState()
        await recordsPanel()
        return
      case 'record-recall':
        state.recallRecord = { id, source: button.dataset.source }
        $('#overlay').innerHTML = ''
        renderScreenState()
        $('#draft').focus()
        toast('이 기록을 다음 질문의 근거로 사용합니다.')
        return
      case 'record-retry': {
        button.disabled = true
        const pending = invoke('finish_session_record', { id })
        void recordsPanel()
        const saved = await pending
        toast((saved.cleanupPending ? '기록 저장됨 · 임시 자료 정리 대기' : '기록 저장됨') + ' · ' + saved.path)
        if ($('#record-list')) await recordsPanel()
        return
      }
      case 'record-delete':
        if (!window.confirm('선택한 공유 기록과 저장한 근거 이미지를 삭제할까요?')) return
        await invoke('discard_session_record', { id })
        if (state.recallRecord?.id === id) state.recallRecord = null
        await recordsPanel()
        renderScreenState()
        return
      case 'record-correct': {
        const scenes = await invoke('record_scenes', { id })
        if (!button.isConnected) return
        if (!scenes.length) {
          toast('정정할 장면 메모가 없습니다.')
          return
        }
        $('#overlay').innerHTML = frame('저장한 장면 정정',
          '<form id="record-correction" class="panel" data-record-id="' + escapeAttribute(id) + '">' +
          '<label class="field">장면<select name="sceneId">' + scenes.map(scene =>
            '<option value="' + escapeAttribute(scene.id) + '">' + escapeHtml(scene.time + ' · ' + scene.text) + '</option>'
          ).join('') + '</select></label>' +
          '<label class="field">정정 내용<textarea name="correction" maxlength="1200" rows="4" required></textarea></label>' +
          '<button type="submit" class="primary">정정 저장</button></form>',
          '<footer class="settings-footer"><button data-action="records">기록 목록</button></footer>')
        $('#record-correction textarea').focus()
        return
      }
    }
  } catch (error) {
    toast(String(error))
    if ($('#record-list')) await recordsPanel()
  }
}

async function ensureChatModel() {
  if (state.connected) return
  await invoke('start_local_server')
  for (let attempt = 0; attempt < 180; attempt += 1) {
    await new Promise(resolve => setTimeout(resolve, 1000))
    try {
      state.availableModels = await invoke('check_connection')
      await readModelCapacity()
      state.connected = true
      state.serverOwned = await invoke('server_status')
      state.connectionError = ''
      if (!state.availableModels.includes(state.settings.model)) {
        state.settings.model = state.availableModels[0]
        await persistSettings()
      }
      sync()
      syncProactiveLoops()
      return
    }
    catch {}
  }
  throw new Error('Gemma 4 E4B 모델이 준비되지 않았습니다.')
}

async function startScreenShare() {
  try {
    if (!screenShare.active) sound.language = 'auto'
    if (!await screenShare.start(state.settings, ensureChatModel)) return
    director.configure(mediaNow(), { mode: 'autonomous', goal: '' })
    syncProactiveLoops()
    toast('화면 공유를 시작했습니다.')
  }
  catch (error) {
    const detail = String(error)
    toast(detail)
    screenSharePanel()
  }
}

async function stopScreenShare() {
  await screenShare.stop()
  toast('화면 공유를 종료했습니다. 이 대화의 중요 장면은 대화를 종료할 때 정리합니다.')
}

function escapeHtml(value) {
  return String(value).replace(/[&<>"']/g, char => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[char])
}
function escapeAttribute(value) { return escapeHtml(value) }

async function persistSettings() {
  const previousModel = state.settings.model
  const saved = await invoke('save_settings', { settings: state.settings })
  state.settings = saved
  if (saved.model !== previousModel) {
    nativeAudioSupported = true
    sound.liveAudioEnabled = !sound.whisperEnabled
  }
}

async function testScreenModels() {
  state.screenTestBusy = true
  const status = $('#screen-model-test')
  if (status) status.textContent = '설정을 저장하고 모델을 확인합니다…'
  try {
    state.settings.serverExecutable = $('#server-executable').value.trim()
    state.settings.baseUrl = $('#base-url').value.trim().replace(/\/$/, '')
    state.settings.model = $('#model-id').value.trim()
    state.settings.embeddingModelPath = $('#embedding-model-path').value.trim()
    state.settings.embeddingProjectorPath = $('#embedding-projector-path').value.trim()
    state.settings.decisionModelPath = $('#decision-model-path').value.trim()
    await persistSettings()
    const result = await verifyScreenModels(invoke, state.settings, (message) => {
      const current = $('#screen-model-test')
      if (current) current.textContent = message
    })
    const message = '연결됨 · 이미지·질의 임베딩 ' + result.dimensions + '차원 · E4B 이미지 응답 · 장면 ' + result.scene + ' · 활동 ' + result.activity
    if (status) status.textContent = message
    toast('화면 모델 연결 확인 완료')
  }
  catch (error) {
    if (status) status.textContent = '확인 실패 · ' + String(error)
    toast(String(error))
  }
  finally {
    state.screenTestBusy = false
    const button = document.querySelector('[data-action="test-screen-models"]')
    if (button) button.disabled = false
  }
}

async function checkConnection() {
  state.connectionError = ''
  const result = $('#connection-result')
  if (result) result.textContent = '로컬 서버에 연결하는 중…'
  try {
    const models = await invoke('check_connection')
    await readModelCapacity()
    state.availableModels = models
    state.connected = true
    state.serverOwned = await invoke('server_status')
    if (!models.includes(state.settings.model)) {
      state.settings.model = models[0]
      await persistSettings()
    }
    state.connectionError = ''
    toast(`로컬 모델 연결됨 · ${models.length}개 모델`)
    if (!state.screenTestBusy && !screenShare.active && $('#overlay').querySelector('[role="dialog"]'))
      settings(state.tab)
  } catch (error) {
    state.connected = false
    state.modelCapacity = null
    state.serverOwned = await invoke('server_status').catch(() => false)
    state.connectionError = String(error)
    if (result) result.textContent = state.connectionError
    toast(state.connectionError)
  }
  sync()
  syncProactiveLoops()
}

async function startLocalServer() {
  state.serverStarting = true
  state.connectionError = ''
  settings('local')
  const result = $('#connection-result')
  if (result) result.textContent = '설정을 저장하고 로컬 모델을 시작합니다…'
  try {
    state.settings.serverExecutable = $('#server-executable').value.trim()
    state.settings.baseUrl = $('#base-url').value.trim().replace(/\/$/, '')
    state.settings.model = $('#model-id').value.trim()
    state.settings.embeddingModelPath = $('#embedding-model-path').value.trim()
    state.settings.embeddingProjectorPath = $('#embedding-projector-path').value.trim()
    state.settings.decisionModelPath = $('#decision-model-path').value.trim()
    await persistSettings()
    const owned = await invoke('start_local_server')
    state.serverOwned = owned
    if (!owned) toast('이 주소에서 실행 중인 서버를 발견해 기존 서버를 유지합니다.')
    else toast('llama.cpp 서버를 시작했습니다. 모델을 준비하는 중입니다.')
    if ($('#connection-result')) $('#connection-result').textContent = '모델 불러오는 중… 처음 시작은 시간이 걸릴 수 있습니다.'
    for (let attempt = 0; attempt < 180; attempt += 1) {
      await new Promise(resolve => setTimeout(resolve, 1000))
      try {
        state.availableModels = await invoke('check_connection')
        await readModelCapacity()
        state.connected = true
        state.serverOwned = await invoke('server_status')
        state.connectionError = ''
        if (!state.availableModels.includes(state.settings.model)) {
          state.settings.model = state.availableModels[0]
          await persistSettings()
        }
        toast(`모델 준비 완료 · ${displayModel()}`)
        return
      } catch {
        state.serverOwned = await invoke('server_status')
        if (!state.serverOwned && attempt > 2) break
      }
    }
    throw new Error('모델 서버가 준비되지 않았습니다. 실행 파일·모델 ID·llama-server.log를 확인해 주세요.')
  } catch (error) {
    state.connectionError = String(error)
    toast(state.connectionError)
  } finally {
    state.serverStarting = false
    if ($('#overlay').querySelector('[role="dialog"]') && state.tab === 'local') settings('local')
    sync()
    syncProactiveLoops()
    const resultAfter = $('#connection-result')
    if (resultAfter && state.connectionError) resultAfter.textContent = state.connectionError
    else if (resultAfter && state.connected) resultAfter.textContent = `연결됨 · ${state.availableModels.join(', ')}`
  }
}
async function submitChat(overrideText = null) {
  const input = $('#draft')
  const content = (overrideText !== null ? String(overrideText) : input.value).trim()
  if (!content || state.busy || state.sessionSwitching || !state.chatSessionId) return
  userActiveAt = mediaNow()
  stopSpeech()
  personal.cancelVerification()
  cancelDecision(null, 'user_answer')
  director.onUserMessage(userActiveAt, state.messages.length + 1)
  if (/^\/terminal(?:\s|$)/.test(content)) {
    // Explicit user input only. Terminal contents stay out of model history.
    if (overrideText === null) input.value = ''
    state.busy = true
    sync()
    addMessage('user', content)
    try {
      shareNotes.collectDue(userActiveAt)
      if (state.connected) await shareNotes.flush()
      const output = await invoke('manual_terminal', { input: content.slice('/terminal'.length).trim() })
      addMessage('assistant', output)
    } catch (error) { addMessage('assistant', String(error), {error:true}) }
    finally { state.busy = false; checkShareNotes(); sync() }
    return
  }
  const isApprovalCommand = /^\/(?:apply|run)\s+\S+$/.test(content)
  if (!state.connected && !isApprovalCommand) {
    toast('먼저 설정에서 로컬 모델 서버 연결을 확인해 주세요.')
    settings('local')
    return
  }
  const submittedAt = performance.now()
  const attachment = overrideText === null && !isApprovalCommand ? state.attachment : null
  const submittedTime = mediaNow()
  const chatSessionId = state.chatSessionId
  shareNotes.collectDue(submittedTime)
  const submittedSamples = screenShare.samples.slice()
  const submittedView = state.screenState.status !== 'delayed' && currentSample(submittedSamples, submittedTime)
  const submittedSession = screenShare.active ? screenShare.sessionToken : null
  const coverageAtSend = submittedSession && state.coverage?.scope?.shareId === submittedSession
    ? state.coverage.recent(submittedTime) : null
  // A question displaces background summarization and proactive output.
  const book = timeline
  book?.split(submittedTime)
  const memory = book?.context(submittedTime, content)
  const frameHistory = [...screenShare.frames, ...screenShare.keyFrames]
  const duringReply = lastSharedReply?.session === submittedSession
    ? book?.observationsDuring(lastSharedReply, submittedTime) || [] : []
  const duringReplyFrame = frameHistory.find(frame => frame.id === duringReply.at(-1)?.frameId)
  const observed = book?.observedFrame(submittedTime, frameHistory, submittedView?.frame.image)
  const workingMemory = director.memory.formatForPrompt(submittedTime)
  const recalled = state.recallRecord
  const conversation = state.events
  const userContext = { ...personalContext(), hasEventMemory: Boolean(conversation?.events.size) }
  let turnPlan = {}
  let answerSources = []
  let replyInputs = null
  let activeRecallUsed = false
  const submittedTrack = captions
  const submittedCaptions = captions?.records(submittedTime) || []
  const audioToken = sound.token
  const includeReplyAudio = Boolean(audioToken && sound.includeReplyAudio)
  const questionScope = eventScope(submittedSession)
  const outstanding = [observingAudio, ...pendingAudio].filter(line => line && line.scope?.shareId === submittedSession &&
    line.scope?.source === questionScope.source && line.end <= submittedTime)
  let situation = null
  const pendingClip = outstanding.filter(line => line.clip && submittedTime - line.end <= 6000)
    .sort((a, b) => b.end - a.end)[0]?.clip
  const liveChatAudioPromise = (audioToken && nativeAudioSupported && sound.liveAudioEnabled)
    ? sound.pullLiveAudio({ maxMs: 4800, forceMusic: true, untilMs: submittedTime }).catch(() => null)
    : Promise.resolve(null)
  const transcript = audioToken && sound.whisperEnabled
    ? invoke('app_transcript', { token: audioToken, at: submittedTime, flush: false })
      .catch(() => ({ records: [], pending: true }))
    : null
  const sounds = sound.recent.filter(item => submittedTime - item.at < 10000 && item.at <= submittedTime && item.labels.length)
  const message = { role: 'user', content, id: crypto.randomUUID() }
  state.messages.push(message)
  addMessage('user', content)
  if (overrideText === null) input.value = ''
  if (attachment) state.attachment = null
  state.busy = true
  state.activeTool = ''
  screenShare.setForegroundBusy(screenShare.active)
  state.requestId = crypto.randomUUID()
  state.mediaTurnSession = submittedSession
  state.firstReplyAt = 0
  state.replyDoneAt = 0
  const requestId = state.requestId
  const assistantNode = addMessage('assistant', '', { streaming: true })
  assistantNode.dataset.requestId = requestId
  sync()
  try {
    if (!isApprovalCommand) {
      if (state.connected) await shareNotes.flush()
      try {
        turnPlan = await personal.prepare(content, message.id, userContext, requestId, submittedView?.frame)
      } catch (error) {
        if (state.requestId !== requestId || (submittedSession && submittedSession !== screenShare.sessionToken)) throw error
        turnPlan = { issue: '이번 입력의 새 지시나 알림은 저장을 확인할 수 없다. 등록했다고 답하지 않는다.' }
        toast('대화 지시 해석을 완료하지 못했습니다. ' + String(error).slice(0,120))
      }
    }
    // Isolate active screen-sharing session turns from older sessions to prevent temporal confusion,
    // while keeping prefix history deterministic for llama.cpp KV cache reuse.
    const historyFloor = screenShare.active
      ? Math.max(0, sessionChatStart - 2, state.messages.length - 24)
      : Math.max(0, state.messages.length - 40)
    const requestMessages = state.messages.slice(historyFloor).map(({ role, content }) => ({ role, content }))
    if (submittedSession && requestMessages.length && !isApprovalCommand) {
      const token = submittedSession
      const frame = submittedView && { ...submittedView.frame, capturedAt: submittedView.at }
      if (token !== screenShare.sessionToken) throw new Error('공유 세션이 종료됐습니다.')
      const evidence = state.useScreenMemory && frame
        ? await screenShare.selectEvidence(content, frame)
        : { frames: frame ? [frame] : [], observations: screenShare.observations.filter(item => item.capturedAt <= submittedTime && submittedTime - item.capturedAt <= 3000).slice(-2) }
      if (token !== screenShare.sessionToken) throw new Error('공유 세션이 종료됐습니다.')
      {
        const useAudio = includeReplyAudio || turnPlan.needsAudio !== false
        const [snapshot, pulledChatAudio] = await Promise.all([transcript, useAudio ? liveChatAudioPromise : null])
        const liveChatAudio = useAudio ? pendingClip || pulledChatAudio?.clip : null
        if (token !== screenShare.sessionToken) throw new Error('공유 세션이 종료됐습니다.')
        const hasAudio = Boolean(audioToken && sound.token === audioToken)
        const attachLiveAudio = Boolean(hasAudio && nativeAudioSupported && sound.liveAudioEnabled &&
          liveChatAudio?.wavBase64 && liveChatAudio.endMs <= submittedTime)
        const dialogue = mergeDialogue(submittedTrack === captions ? submittedCaptions : [],
          hasAudio ? (snapshot?.records || []).filter(line => line.end <= submittedTime) : [])
        const line = dialogue.at(-1)
        const interval = attachLiveAudio ? liveChatAudio : line && { startMs: line.start, endMs: line.end }
        const aligned = audioSample(submittedSamples, interval)
        const frames = questionFrames(submittedView, aligned, [duringReplyFrame, observed, ...evidence.frames], state.useScreenMemory ? 3 : 2, submittedTime)
        const validMemory = (memory && sound.token === audioToken && submittedTrack === captions) ? memory : null
        const contextBlock = formatScreenContext({
          observations: evidence.observations.filter(item => item.capturedAt <= submittedTime),
          memory: validMemory,
          sounds: hasAudio ? sounds : [],
          pendingAudio: Boolean(hasAudio && !attachLiveAudio && snapshot?.pending),
        })
        const audioStateLine = hasAudio && pulledChatAudio?.hint ? `[현재 오디오 상태] ${pulledChatAudio.hint}` : ''
        const contextSections = [
          !submittedView ? '[화면 상태] 질문 시각의 새 화면을 확인하지 못했습니다. 시각이 붙은 이전 관찰만 참고합니다.' : '',
          workingMemory && sound.token === audioToken ? `[실시간 작업 기억 (방금까지 이해한 내용)]\n${workingMemory}` : '',
          audioStateLine,
          contextBlock,
        ].filter(Boolean).join('\n\n')
        const parts = [{ type: 'text', text: content }]
        situation = conversation?.situation(questionScope, submittedTime, outstanding, hasAudio, { recipient: 'chat', knownBy: mediaNow() })
        if (situation && coverageAtSend) situation.coverageAtQuestion = coverageAtSend
        if (situation) parts.push(...situationParts(situation))
        if (contextSections) parts.push({ type: 'text', text: contextSections })
        if (duringReply.length) {
          parts.push({ type: 'text', text:
            '[직전 답변 생성 도중 캡처된 장면]\n' +
            duringReply.map(event => `${new Date(event.end).toISOString()} · ${event.text}`).join('\n'),
            airi_evidence_window: 'previous_reply' })
        }
        if (attachLiveAudio) {
          parts.push({
            type: 'text',
            text: `Captured audio from ${new Date(liveChatAudio.startMs).toISOString()} to ${new Date(liveChatAudio.endMs).toISOString()}. 이 구간에서 들린 소리이며 질문 시점 화면과 화자·사건이 같다고 단정하지 않는다.${aligned ? '' : ' 같은 시각에 관찰된 화면은 없다.'}`,
            airi_evidence_window: 'current_view',
          })
          parts.push({
            type: 'input_audio',
            input_audio: { data: liveChatAudio.wavBase64, format: 'wav' },
            airi_evidence_window: 'current_view',
          })
        }
        for (const { frame, roles } of frames) {
          const previous = duringReply.some(event => event.frameId === frame.id) &&
            roles.every(({ role }) => role === '이전 장면 참고')
          const current = roles.some(({ role }) => role === '질문을 보낼 때의 화면')
          const window = previous ? { airi_evidence_window: 'previous_reply' }
            : current ? { airi_evidence_window: 'current_view' } : {}
          const times = roles.map(({ at, role }) => {
            return new Date(at).toISOString() + ' (' + (previous ? '직전 답변 생성 도중 관찰한 화면' : role) + ')'
          })
          parts.push({ type: 'text', text: 'Captured screen frame at ' + times.join(', ') + '.', ...window })
          parts.push({ type: 'image_url', image_url: { url: frame.image }, ...window })
          if (frame.motion?.kind === 'motion') {
            parts.push({ type: 'text', text: `이 이미지까지의 픽셀 변화 후보 ${frame.motion.direction} · 간격 ${frame.motion.frameDeltaMs}ms` })
          }
        }
        requestMessages[requestMessages.length - 1].content = parts
        const quoted = dialoguePart(dialogue)
        if (quoted) parts.push({ ...quoted, airi_evidence_window: 'current_view' })
      }
    } else if (!screenShare.active && requestMessages.length && !isApprovalCommand) {
      const desktopLine = state.settings.desktopAwareness !== false && director.focusGate.lastSettled
        ? `- desktop:focus: ${director.focusGate.lastSettled.appName}${director.focusGate.lastSettled.title ? ` — ${director.focusGate.lastSettled.title}` : ''}`
        : ''
      const mindLines = director.mind.summaryLines().map(l => `- agent:mind: ${l}`)
      const ctxLines = [desktopLine, ...mindLines].filter(Boolean)
      if (ctxLines.length) {
        requestMessages[requestMessages.length - 1].content = `${content}\n\n[Context]\n${ctxLines.join('\n')}`
      }
    }
    if (attachment) {
      const last = requestMessages.at(-1)
      const parts = Array.isArray(last.content) ? last.content : [{ type: 'text', text: last.content }]
      parts.push({ type: 'text', airi_evidence_window:'user_attachment', text: 'User attached image · ' + attachment.name })
      parts.push({ type: 'image_url', airi_evidence_window:'user_attachment', image_url: { url: attachment.image } })
      last.content = parts
    }
    const inputLimit = Math.max(1024, Math.floor((state.modelCapacity?.context || 6144) * 0.9) - 1600)
    let fitted = fitScreenRequest(requestMessages, inputLimit)
    const contentParts = requestMessages.at(-1).content
    if (submittedSession && !isApprovalCommand &&
      (historyFloor > Math.max(0, sessionChatStart - 2) || fitted.length < requestMessages.length ||
        (Array.isArray(contentParts) && fitted.at(-1).content.length < contentParts.length))) {
      shareNotes.beforeContextTrim(submittedTime)
    }
    if (state.connected) await shareNotes.flush()
    if (!isApprovalCommand) {
      if (turnPlan.handled) {
        await saveSessionMessages(chatSessionId)
        if (submittedSession && submittedSession === screenShare.sessionToken &&
            turnPlan.ops?.some(operation => operation.kind === 'watch')) {
          void runSilentPerception()
        }
      }
      if (submittedSession && submittedSession !== screenShare.sessionToken) throw Error('공유 세션이 종료됐습니다.')
      const day = new Date(submittedTime)
      const recallDay = groundedRecallDay(turnPlan.day, content, submittedTime)
      if (recallDay === 'yesterday') day.setDate(day.getDate() - 1)
      day.setHours(0, 0, 0, 0)
      const end = new Date(day)
      end.setDate(end.getDate() + 1)
      const byDay = recallDay !== 'any'
      const progressRange = percentageBounds(content)
      if (progressRange?.exactRange && !recalled && !turnPlan.handled && turnPlan.evidence === 'current_view') {
        turnPlan.evidence = 'flow'
      }
      const flowRequest = turnPlan.evidence === 'flow' && !recalled && !turnPlan.recall
      const flow = flowRequest && conversation?.continuity({
        cutoff: submittedTime, shareId: submittedSession, range: progressRange, videoOnly: turnPlan.videoOnly === true,
      })
      const focused = ['current_view', 'previous_reply'].includes(turnPlan.evidence)
      const eventHits = !flowRequest && !recalled && (!focused || turnPlan.recall) && !turnPlan.handled
        ? (conversation?.search({
            text: [content, turnPlan.recall].filter(Boolean).join(' '), cutoff: submittedTime,
            ...(submittedSession && turnPlan.evidence === 'share_recall' ? questionScope : {}),
            from: byDay ? +day : 0, until: byDay ? +end : Infinity,
          }) || []).filter(event => !turnPlan.corrected || event.state === 'correction')
        : []
      let recallStatus = ''
      if ((recalled && recalled === state.recallRecord) || turnPlan.recall) {
        const hits = await invoke('search_session_memory', { query: turnPlan.recall || content, selected: recalled?.id || null,
          from: byDay ? +day : null, until: byDay ? +end : null, corrected: Boolean(turnPlan.corrected) })
        if (recalled === state.recallRecord) {
          if (turnPlan.recall) scopeArchiveQuestion(requestMessages, Boolean(turnPlan.compareCurrent))
          attachRecordedMemory(requestMessages, hits, Boolean(turnPlan.recall))
          answerSources = hits.map(({image, ...source}) => source)
          if (!hits.length && !eventHits.length) recallStatus = '[저장 문서 검색 결과 0건] 아래의 세션 관찰에서도 요청한 내용을 확인할 수 없으면 미확인으로 답한다.'
        }
      }
      if (submittedSession && !recalled && (turnPlan.evidence === 'share_recall' || turnPlan.recall)) {
        const currentRecords = conversation.recallParts(questionScope, [content, turnPlan.recall].filter(Boolean).join(' '),
          submittedTime, situation?.unread, { from: byDay ? +day : 0, until: byDay ? +end : Infinity,
            corrected: Boolean(turnPlan.corrected) })
        if (currentRecords.length) {
          const last = requestMessages.at(-1)
          if (turnPlan.evidence === 'share_recall') scopeArchiveQuestion(requestMessages)
          if (!Array.isArray(last.content)) last.content = [{ type:'text',text:last.content }]
          last.content.push(...currentRecords)
          activeRecallUsed = true
        }
      }
      if (eventHits.length) {
        const last = requestMessages.at(-1)
        const parts = Array.isArray(last.content) ? last.content : [{ type: 'text', text: last.content }]
        parts.push(...recalledRecordParts(eventHits))
        const pastImage = eventHits.map(event => conversation.images.get(event.visual?.frameId)).find(Boolean)
        if (pastImage && !parts.some(part => part.type === 'image_url')) {
          parts.push({ type: 'text', text: 'Captured screen frame at ' + new Date(pastImage.capturedAt).toISOString() + ' (과거 사건)' })
          parts.push({ type: 'image_url', image_url: { url: pastImage.image }, airi_evidence_window: 'archive' })
        }
        last.content = parts
        answerSources = [...eventHits.map(event => conversation.source(event)), ...answerSources].slice(0, 4)
      }
      if (flowRequest) {
        if (progressRange || turnPlan.videoOnly) scopeArchiveQuestion(requestMessages, false)
        const last = requestMessages.at(-1)
        const parts = Array.isArray(last.content) ? last.content : [{ type: 'text', text: last.content }]
        const budget = Math.min(1700, Math.max(820, inputLimit - (progressRange ? 400 : 1450)))
        const keys = []
        const text = flow ? continuityContext(flow, budget, keys) : '[대화 흐름 근거] 저장된 관찰 기록이 비어 있다.'
        parts.push({ type: 'text', text, airi_evidence_window: 'conversation_flow', airi_record_keys: keys })
        last.content = parts
        if (flow) answerSources = flow.evidence.map(event => conversation.source(event))
      }
      const noteContext = [flowRequest && (progressRange || turnPlan.videoOnly) ? '' : shareNotesContext(state.shareNotes, submittedTime),
        recallStatus, turnPlan.issue].filter(Boolean).join('\n')
      if (noteContext) {
        const last = requestMessages.at(-1)
        if (Array.isArray(last.content)) last.content.splice(1, 0, { type: 'text', text: noteContext })
        else last.content += '\n\n' + noteContext
      }
      const instructions = personal.contextText()
      if (instructions) {
        const last = requestMessages.at(-1)
        if (Array.isArray(last.content)) last.content.splice(1, 0, { type:'text', text:instructions, airi_evidence_window:'session_instruction' })
        else last.content += '\n\n'+instructions
      }
      fitted = fitScreenRequest(requestMessages, inputLimit)
    }
    if (submittedSession && submittedSession !== screenShare.sessionToken) throw new Error('공유 세션이 종료됐습니다.')
    state.sentAt = performance.now()
    state.prepMs = Math.round(state.sentAt - submittedAt)
    const pendingWatch = state.pendingWatch && state.pendingWatch.expiresAt > mediaNow() ? state.pendingWatch : null
    const companionState = {
      personalOnly: turnPlan.shareControl === false && !pendingWatch,
      questionEvidence: activeRecallUsed ? 'share_recall' : ['current_view','previous_reply','flow','other'].includes(turnPlan.evidence) ? turnPlan.evidence : null,
      screenSharing: Boolean(screenShare.active && screenShare.stream),
      sourceName: state.screenState.sourceName || '',
      audioSharing: Boolean(sound.token),
      watchMode: isProactiveActive() ? (director.mode === 'briefing' ? 'briefing' : 'watch') : 'off',
      watchGoal: director.goal || '',
      awaitingWindowChoice: Boolean(pendingWatch),
      pendingWatchMode: pendingWatch?.mode || '',
      pendingWatchGoal: pendingWatch?.goal || '',
      pendingDurationSec: Number(pendingWatch?.durationSec || 0),
      pendingWindows: pendingWatch?.windows || [],
    }
    const modelRequestedAt = mediaNow()
    const result = await invoke('agent_chat_with_inputs', {
      typed: content,
      requestId,
      messages: fitted,
      companionState,
    })
    const completion = result.text
    if (submittedSession || result.inputs?.historyEvidence) replyInputs = result.inputs
    if (submittedSession && submittedSession !== screenShare.sessionToken) throw new Error('공유 세션이 종료됐습니다.')
    if (submittedSession && completion?.trim() && state.requestId === requestId) {
      const recordKeys = result.inputs?.recordKeys || []
      conversation?.acknowledge(submittedSession, 'chat', recordKeys)
      const existing = new Set(answerSources.map(source => source.conversationEventId))
      for (const record of conversation?.recordsForKeys(recordKeys) || []) {
        if (!existing.has(record.id)) answerSources.push(conversation.source(record))
      }
      beginTrace(submittedSession, requestId, submittedTime, modelRequestedAt)('answer_input', 'completed', {
        ...(coverageAtSend?.lastCaptureAt != null ? { questionCaptureAt:coverageAtSend.lastCaptureAt } : {}),
        ...(coverageAtSend?.lastObservationAt != null ? { questionObservationAt:coverageAtSend.lastObservationAt } : {}),
        ...(questionScope.scopeId ? { scopeId:questionScope.scopeId } : {}),
        detail: JSON.stringify({ route: turnPlan.evidence, day: turnPlan.day, corrected: turnPlan.corrected, recall: Boolean(turnPlan.recall), sessionRecall: activeRecallUsed }),
        recordKeys, requestStartedAt: modelRequestedAt, ...(state.firstReplyAt ? { firstTextAt: state.firstReplyAt } : {}),
        ...(situation?.latestVisualAt != null ? { latestVisualAt: situation.latestVisualAt } : {}),
      })
    }
    if (typeof completion === 'string' && completion && assistantNode.querySelector('.bubble').textContent !== completion) {
      assistantNode.querySelector('.bubble').textContent = completion
    }
  } catch (error) {
    if (state.requestId === requestId) {
      const detail = String(error)
      assistantNode.querySelector('.bubble').textContent = `모델 요청 실패: ${detail}`
      assistantNode.querySelector('.bubble').style.color = '#a8463b'
      state.connectionError = detail
      toast(detail)
      if (audioToken && detail.includes('audio_input_unsupported')) {
        void useWhisperFallback(audioToken)
      }
    }
  } finally {
    if (state.requestId === requestId) {
      const bubble = assistantNode.querySelector('.bubble')
      const answer = bubble.textContent
      if (answer.trim() && !answer.startsWith('모델 요청 실패:')) {
        if (submittedSession && screenShare.sessionToken === submittedSession && state.firstReplyAt) {
          lastSharedReply = { session: submittedSession, from: state.firstReplyAt,
            until: state.replyDoneAt || mediaNow(), frameId: submittedView?.frame.id }
        }
        const reply = { role: 'assistant', content: answer, id:crypto.randomUUID(), sources:answerSources, replyInputs }
        state.messages.push(reply)
        decorateMessage(assistantNode, reply)
        attachApprovalActions(bubble.parentElement, answer)
        if (!isApprovalCommand) speakReply(answer)
      } else if (!answer.trim()) {
        bubble.textContent = '모델에서 응답 텍스트를 받지 못했습니다.'
        state.messages.push({ role: 'assistant', content: bubble.textContent })
      }
      state.pendingAssistant = null
      const savingReply = saveSessionMessages(chatSessionId)
      state.requestId = null
      state.mediaTurnSession = null
      state.busy = false
      state.activeTool = ''
      userActiveAt = mediaNow()
      checkShareNotes()
      if (book && timeline === book) {
        book.split(mediaNow() + 1)
      }
      personal.wake()
      if (!isApprovalCommand && !turnPlan.handled && answer.trim() && !answer.startsWith('모델 요청 실패:')) {
        director.onUserMessage(mediaNow(), state.messages.length)
        // Decision lane is independent of Perception lane — run followup right away!
        setTimeout(() => {
          if (state.chatSessionId === chatSessionId) void runPostChatFollowup(content, answer)
        }, 300)
      }
      if (canObserveShare() && mediaNow() - director.lastPerceptionAt >= 2600) {
        setTimeout(() => { void runSilentPerception({ catchUp: true }) }, 200)
      }
      try { await savingReply } catch (error) { toast(`대화 기록 저장 오류: ${error}`) }
      sync()
    }
  }
}

async function initialize() {
  if (!invoke || !listen) {
    state.connectionError = '데스크톱 앱에서 실행해 주세요.'
    sync()
    return
  }
  state.settings = await invoke('get_settings')
  state.serverOwned = await invoke('server_status')
  await applyChatSession(await invoke('active_chat_session'))
  state.unlisten.push(await listen('companion-control', async ({ payload }) => {
    if (!payload?.action) return
    if (payload.action === 'await_window_choice') {
      state.awaitingWindowChoice = true
      state.pendingWatch = {
        mode: payload.pendingWatchMode || 'watch',
        goal: payload.pendingWatchGoal || '',
        durationSec: Number(payload.pendingDurationSec || 0),
        windows: Array.isArray(payload.windowChoices) ? payload.windowChoices.slice(0, 15) : [],
        expiresAt: mediaNow() + 60_000,
      }
      updateCompanionBadge()
      return
    }
    if (payload.action === 'set_watch') {
      state.awaitingWindowChoice = false
      state.pendingWatch = null
      if (payload.watchMode === 'off') {
        state.sessionWatchMode = 'off'
        director.configure(mediaNow(), { mode: 'autonomous', goal: '', durationSec: 0 })
        cancelDecision(null, 'session_off')
        clearSparkQueue('session_off')
        syncProactiveLoops()
        toast('능동 먼저 말 걸기·실시간 브리핑을 중지했습니다.')
      } else {
        state.sessionWatchMode = payload.watchMode
        director.configure(mediaNow(), {
          mode: payload.watchMode === 'briefing' ? 'briefing' : 'autonomous',
          goal: payload.watchGoal || '',
          durationSec: Number(payload.durationSec || 0),
        })
        syncProactiveLoops()
        toast(payload.watchMode === 'briefing'
          ? `실시간 화면 브리핑(${payload.durationSec ? payload.durationSec + '초' : '계속'})을 시작합니다.`
          : '상시 능동 동반자 모드를 켰습니다.')
      }
      return
    }
    if (payload.action === 'start_window_share') {
      state.awaitingWindowChoice = false
      state.pendingWatch = null
      const source = { window: payload.window, pid: payload.pid, title: payload.title }
      const previousMode = state.sessionWatchMode
      // Set the initial mode before the share exposes its controls, so a subsequent switch wins.
      state.sessionWatchMode = payload.watchMode || null
      try {
        sound.language = 'auto'
        if (await screenShare.startWindow(source, state.settings, ensureChatModel)) {
          if (!sound.token && !state.audioSelection) {
            sound.sources = [source, ...sound.sources.filter(item => audioSourceKey(item) !== audioSourceKey(source))]
            state.audioSelection = audioSourceKey(source)
          }
          director.configure(mediaNow(), {
            mode: state.sessionWatchMode === 'briefing' ? 'briefing' : 'autonomous',
            goal: payload.watchGoal || '',
            durationSec: Number(payload.durationSec || 0),
          })
          syncProactiveLoops()
          toast(isSharingActive() ? `${source.title} 창을 공유합니다. 소리 공유는 별도로 켤 수 있습니다.` : state.screenState.error)
        }
      } catch (error) {
        if (!screenShare.active && state.sessionWatchMode === (payload.watchMode || null)) state.sessionWatchMode = previousMode
        toast('창 공유 시작 실패 · ' + String(error))
      }
      sync()
    }
  }))
  state.unlisten.push(await listen('agent-tool', ({payload}) => {
    if (payload.requestId !== state.requestId || !state.pendingAssistant) return
    state.activeTool = payload.phase === 'started' ? payload.tool : ''
    updateCompanionBadge()
    const parent = state.pendingAssistant.parentElement
    const status = parent.querySelector('.tool-status') || document.createElement('small')
    status.className = 'hint tool-status'
    const labels = { started: '실행 중', completed: '완료', failed: '실패' }
    status.textContent = payload.tool + ' · ' + (labels[payload.phase] || payload.phase)
    if (!status.parentElement) parent.append(status)
  }))
  state.unlisten.push(await listen('chat-delta', event => {
    const payload = event.payload
    if (payload.requestId !== state.requestId || !state.pendingAssistant) return
    if (state.mediaTurnSession && state.mediaTurnSession !== screenShare.sessionToken) return
    if (!state.firstReplyAt && payload.content) {
      state.firstReplyAt = mediaNow()
      personal.wake()
    }
    if (!state.pendingAssistant.textContent && payload.content) {
      const timing = document.createElement('small')
      timing.className = 'hint'
      timing.textContent = '전송 준비 ' + state.prepMs + 'ms · 모델 요청부터 첫 응답 ' + Math.round(performance.now() - state.sentAt) + 'ms'
      state.pendingAssistant.parentElement.append(timing)
    }
    state.pendingAssistant.textContent += payload.content
    $('#messages').scrollTop = $('#messages').scrollHeight
  }))
  state.unlisten.push(await listen('chat-finished', event => {
    if (event.payload.requestId === state.requestId) {
      state.replyDoneAt = mediaNow()
      if (event.payload.error) toast(event.payload.error)
    }
  }))
  sync()
  await checkConnection()
}

document.addEventListener('click', async event => {
  const button = event.target.closest('button')
  if (!button) return
  if (button.dataset.approveCommand) {
    if (state.busy) return
    const cmd = button.dataset.approveCommand
    button.disabled = true
    await submitChat(cmd)
    return
  }
  if (button.id === 'mind-strip-hide') {
    state.mindStripHidden = true
    updateMindStrip()
    return
  }
  if (button.id === 'mind-strip-show') {
    state.mindStripHidden = false
    updateMindStrip()
    return
  }
  if (button.id === 'voice-toggle-button') {
    state.settings.voiceEnabled = !state.settings.voiceEnabled
    if (!state.settings.voiceEnabled) stopSpeech()
    try { await persistSettings() } catch {}
    updateCompanionBadge()
    toast(state.settings.voiceEnabled ? '동반자 음성 출력을 켰습니다.' : '동반자 음성 출력을 껐습니다.')
    return
  }
  if (button.dataset.tab) { settings(button.dataset.tab); return }
  if (button.dataset.open) {
    $('#tools').hidden = true
    if (button.dataset.open === 'share') screenSharePanel()
    else if (button.dataset.open === 'history') { state.recordSessionFilter = null; await recordsPanel() }
    else settings(button.dataset.open)
    return
  }
  if (['settings-button', 'model-button', 'connect-button'].includes(button.id)) { settings(); return }
  if (button.id === 'quick-share') { screenSharePanel(); return }
  if (button.id === 'tools-button') { $('#tools').hidden = !$('#tools').hidden; button.setAttribute('aria-expanded', String(!$('#tools').hidden)); return }
  if (button.id === 'attach') {
    if (state.busy) return
    if (state.attachment) {
      state.attachment = null
      sync()
      return
    }
    $('#file').click()
    return
  }
  if (button.id === 'sessions-button') { await chatSessionsPanel(); return }
  const action = button.dataset.action
  if (action === 'personal-memory') { personalPanel(); return }
  if (action === 'new-chat-session') { await openChatSession(crypto.randomUUID(), true); return }
  if (action === 'select-chat-session') { await openChatSession(button.dataset.id); return }
  if (action === 'import-chat-sessions') { $('#airi-session-file').click(); return }
  if (action === 'chat-session-files') { state.recordSessionFilter = state.chatSessionId; await recordsPanel(); return }
  if (action === 'records') {
    if (!$('#record-list') && !$('#record-correction')) state.recordSessionFilter = null
    await recordsPanel()
    return
  }
  if (action?.startsWith('record-')) { await handleRecordAction(button); return }
  if (action === 'test-voice') {
    const prev = state.settings.voiceEnabled
    state.settings.voiceEnabled = true
    speakReply('안녕하세요, 실시간 동반자 아이리입니다. 화면과 소리를 함께 보고 대화할 준비가 되었어요.')
    state.settings.voiceEnabled = prev
    return
  }
  if (action === 'stop-voice') {
    stopSpeech()
    if ($('#overlay').querySelector('[role="dialog"]') && state.tab === 'voice') settings('voice')
    return
  }
  if (captions && action?.startsWith('caption-')) {
    if (action === 'caption-play') {
      const position = parseTime($('#caption-position').value)
      if (!Number.isFinite(position)) { toast('재생 시각을 분:초 또는 시:분:초로 입력해 주세요.'); return }
      captions.play(position, mediaNow())
    } else if (action === 'caption-pause') captions.pause(mediaNow())
    else if (action === 'caption-clear') { captions = null; captionLoad++ }
    screenSharePanel()
    return
  }
  if (action === 'close') { $('#overlay').innerHTML = ''; if (lastFocus?.isConnected) lastFocus.focus(); return }
  if (action === 'start-share') { await startScreenShare(); return }
  if (action === 'video-region') {
    if (screenShare.videoRegion) { screenShare.setVideoRegion(null); screenSharePanel() }
    else chooseVideoRegion()
    return
  }
  if (action === 'audio-sources' && screenShare.stream && !sound.token) {
    const token = screenShare.sessionToken
    try {
      const sources = await invoke('audio_sources')
      if (screenShare.sessionToken !== token || !screenShare.stream || sound.token) return
      sound.sources = sources
      if (!selectedAudioSource()) state.audioSelection = ''
      if ($('#audio-source') && screenShare.stream) screenSharePanel()
    } catch (error) { toast(String(error)) }
    return
  }
  if (action === 'stop-share') { await stopScreenShare(); screenSharePanel(); return }
  if (action === 'check') { await checkConnection(); return }
  if (action === 'test-screen-models') { await testScreenModels(); return }
  if (action === 'save-check') {
    state.settings.serverExecutable = $('#server-executable').value.trim()
    state.settings.baseUrl = $('#base-url').value.trim().replace(/\/$/, '')
    state.settings.model = $('#model-id').value.trim()
    state.settings.embeddingModelPath = $('#embedding-model-path').value.trim()
    state.settings.embeddingProjectorPath = $('#embedding-projector-path').value.trim()
    state.settings.decisionModelPath = $('#decision-model-path').value.trim()
    try { await persistSettings(); await checkConnection() } catch (error) { toast(String(error)) }
    return
  }
  if (action === 'start-server') { await startLocalServer(); return }
  if (action === 'stop-server') {
    try {
      const stopped = await invoke('stop_local_server')
      state.serverOwned = false
      if (stopped) toast('앱이 시작한 llama.cpp 서버를 종료했습니다.')
      try { await checkConnection() } catch {}
      settings('local')
    } catch (error) { toast(String(error)) }
    return
  }
  if (action === 'apply') {
    try {
      if (state.tab === 'roles') {
        state.settings.model = $('#chat-model').value
        if ($('#companion-tone-select')) state.settings.companionTone = $('#companion-tone-select').value
        if ($('#proactive-enabled-toggle')) setProactiveSelection($('#proactive-enabled-toggle').checked)
        if ($('#desktop-awareness-toggle')) state.settings.desktopAwareness = $('#desktop-awareness-toggle').checked
        const rawNotes = $('#user-profile-notes')?.value || ''
        state.settings.userProfile = rawNotes.split(/\r?\n/).map(s => s.trim()).filter(Boolean).slice(0, 5)
      }
      if (state.tab === 'voice' && $('#voice-enabled-toggle')) {
        state.settings.voiceEnabled = $('#voice-enabled-toggle').checked
        if (!state.settings.voiceEnabled) stopSpeech()
      }
      if (state.tab === 'local') {
        state.settings.serverExecutable = $('#server-executable').value.trim()
        state.settings.baseUrl = $('#base-url').value.trim().replace(/\/$/, '')
        state.settings.model = $('#model-id').value.trim()
        state.settings.embeddingModelPath = $('#embedding-model-path').value.trim()
        state.settings.embeddingProjectorPath = $('#embedding-projector-path').value.trim()
        state.settings.decisionModelPath = $('#decision-model-path').value.trim()
      }
      await persistSettings()
      syncProactiveLoops()
      if (state.tab === 'local') await checkConnection()
      else { sync(); $('#overlay').innerHTML = ''; if (lastFocus?.isConnected) lastFocus.focus(); toast('설정을 적용했습니다.') }
    } catch (error) { toast(String(error)) }
  }
})

document.addEventListener('submit', async event => {
  if (event.target.id === 'chat-form') { event.preventDefault(); submitChat() }
  if (event.target.id === 'record-correction') {
    event.preventDefault()
    const form = event.target
    const button = form.querySelector('button[type="submit"]')
    button.disabled = true
    const data = new FormData(form)
    try {
      await invoke('correct_session_scene', { id: form.dataset.recordId, sceneId: data.get('sceneId'), correction: data.get('correction') })
      toast('장면 정정을 저장했습니다.')
      if (form.isConnected) await recordsPanel()
    } catch (error) {
      button.disabled = false
      toast(String(error))
    }
  }
})
document.addEventListener('input', event => {
  if (event.target.id === 'draft') {
    userActiveAt = mediaNow()
    stopSpeech()
    cancelDecision('decide', 'user_typing')
  }
})
document.addEventListener('change', async event => {
  if (event.target.id === 'airi-session-file') {
    const file = event.target.files[0]
    if (!file) return
    try {
      const count = await invoke('import_airi_chat_sessions', { data: await file.text() })
      toast(`AIRI 대화 ${count}개를 가져왔습니다.`)
      if ($('#chat-session-list')) await chatSessionsPanel()
    } catch (error) {
      toast('AIRI 대화를 가져오지 못했습니다. ' + String(error))
    }
    return
  }
  if (event.target.id === 'file') {
    const file = event.target.files[0]
    event.target.value = ''
    if (!file || state.busy) return
    if (!['image/jpeg', 'image/png', 'image/webp'].includes(file.type) || file.size > 8 * 1024 * 1024) {
      toast('8MiB 이하의 JPEG, PNG 또는 WebP 이미지를 선택해 주세요.')
      return
    }
    try {
      const bitmap = await createImageBitmap(file)
      try {
        const canvas = document.createElement('canvas')
        const scale = Math.min(1, 1280 / bitmap.width, 720 / bitmap.height)
        canvas.width = Math.max(1, Math.floor(bitmap.width * scale))
        canvas.height = Math.max(1, Math.floor(bitmap.height * scale))
        canvas.getContext('2d').drawImage(bitmap, 0, 0, canvas.width, canvas.height)
        state.attachment = { name: file.name.slice(0, 100), image: canvas.toDataURL('image/jpeg', 0.85) }
        sync()
        toast('이미지를 첨부했습니다. 첨부 버튼을 다시 누르면 해제합니다.')
      } finally {
        bitmap.close()
      }
    } catch (error) {
      toast('이미지를 열지 못했습니다. ' + String(error))
    }
    return
  }
  if (event.target.id === 'voice-enabled-toggle') {
    state.settings.voiceEnabled = event.target.checked
    if (!state.settings.voiceEnabled) stopSpeech()
    try { await persistSettings() } catch {}
    updateCompanionBadge()
  }
  if (event.target.id === 'save-scene-notes') await changeRecording(event.target.checked)
  if (event.target.id === 'initiative-toggle') {
    setProactiveSelection(event.target.checked, true)
    try { await persistSettings() } catch {}
    syncProactiveLoops()
  }
  if (event.target.id === 'transcript-language' && screenShare.stream) {
    const choice = event.target.value
    const token = sound.token
    const session = screenShare.sessionToken
    state.languageChanging = true
    event.target.disabled = true
    try {
      if (token) await invoke('set_transcript_language', { token, language: choice })
      if (session === screenShare.sessionToken) sound.language = choice
    } catch (error) { toast(String(error)) }
    finally {
      if (session === screenShare.sessionToken) {
        state.languageChanging = false
        if ($('#transcript-language')) screenSharePanel()
      }
    }
    return
  }
  if (event.target.id === 'caption-file' && screenShare.stream) {
    const file = event.target.files[0]
    if (!file) return
    const load = ++captionLoad
    try {
      if (file.size > 4 * 1024 * 1024) throw Error('4 MiB 이하의 자막 파일을 선택해 주세요.')
      const cues = parseCaptions(await file.text())
      if (captionLoad !== load || !screenShare.stream) return
      captions = new CaptionTrack(cues, file.name)
      if ($('#caption-file')) screenSharePanel()
    } catch (error) { if (captionLoad === load) toast(String(error)) }
  }
  if (event.target.id === 'audio-source') {
    state.audioSelection = event.target.value
    if ($('#audio-toggle')) $('#audio-toggle').disabled = !screenShare.stream || !selectedAudioSource()
  }
  if (event.target.id === 'audio-toggle') {
    const source = selectedAudioSource()
    if (event.target.checked && screenShare.stream && source) {
      void sound.start(source, { enableWhisper: !nativeAudioSupported, record: recording }).catch(error => toast(String(error)))
      syncProactiveLoops()
    } else void sound.stop()
  }
  if (event.target.id === 'reply-audio-mode') sound.includeReplyAudio = event.target.value === 'include'
  if (event.target.id === 'screen-memory-toggle') {
    state.useScreenMemory = event.target.checked
    void screenShare.setMemorySearchEnabled(Boolean(state.useScreenMemory))
    renderScreenState()
  }
})
document.addEventListener('keydown', event => {
  if (event.key === 'Escape') stopSpeech()
  if (event.key === 'Escape' && state.busy && state.requestId) void invoke('cancel_agent_turn', { id: state.requestId }).catch(error => toast(String(error)))
  if (event.key === 'Escape') { $('#overlay').innerHTML = ''; if (lastFocus?.isConnected) lastFocus.focus() }
  if (event.target.id === 'draft' && event.key === 'Enter' && !event.shiftKey && !event.isComposing) { event.preventDefault(); $('#chat-form').requestSubmit() }
  const dialog = document.querySelector('[role="dialog"]')
  if (dialog && event.key === 'Tab') {
    const focusable = [...dialog.querySelectorAll('button,input,select,textarea,summary')].filter(element => !element.disabled && element.getClientRects().length)
    if (event.shiftKey && document.activeElement === focusable[0]) { event.preventDefault(); focusable.at(-1).focus() }
    else if (!event.shiftKey && document.activeElement === focusable.at(-1)) { event.preventDefault(); focusable[0].focus() }
  }
})

initialize().catch(error => { state.connectionError = String(error); sync(); toast(state.connectionError) })
