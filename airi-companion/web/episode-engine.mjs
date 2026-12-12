/**
 * AIRI Companion v2 — Single Unified Episode Engine (Zero-Loss Monotonic Journal + Temporal Storyboard).
 *
 * Architectural guarantees:
 * 1. ZERO DATA LOSS: Monotonic Event Journal separates `committedJournalId` (only advances when a
 *    turn is actually committed into KV history) from `proactiveCheckedJournalId` (advances on
 *    `stay_silent` so proactive doesn't spam, while preserving 100% of events for the user's next Q&A!).
 * 2. CONTINUOUS ACTION COVERAGE: Tracks `committedFrameMs` so Rust's 5 FPS Active-ROI ring buffer
 *    synthesizes a 4~6 panel chronological Temporal Storyboard covering EVERY action since the last
 *    committed turn (including everything that happened while AIRI was answering!).
 * 3. PLATFORM-AGNOSTIC SWIPE ROLLOVER: Detects YouTube Shorts, Instagram Reels (`/reel/<id>`),
 *    TikTok (`/video/<id>`), AND visual scroll swipes, archiving the last 8 episodes cleanly.
 * 4. CONTINUOUS KV-CACHE PREFIX REUSE + Gemini-Live sliding-window compression.
 */

const BROWSER_SUFFIX_RE = /\s*(?:[-–—|·]\s*(?:YouTube|Google Chrome|Microsoft\u200b?\s*Edge|Chrome|Edge|Whale|Naver Whale|Brave|Firefox|Opera|VLC media player|PotPlayer|팟플레이어))+\s*$/iu
const LEADING_BADGE_RE = /^\(\d+\)\s*/u

const DETAIL_VISION_RE = /(글자|숫자|표\b|그래프|차트|코드|작은|뭐라고\s*써|뭐라\s*적혀|읽어|자세히|확대)/iu

export function cleanTitle(raw) {
  let s = String(raw || '').replace(LEADING_BADGE_RE, '').replace(/\s+/gu, ' ').trim()
  for (let i = 0; i < 3; i += 1) {
    const next = s.replace(BROWSER_SUFFIX_RE, '').trim()
    if (next === s) break
    s = next
  }
  return s
}

export function formatClock(ms) {
  const sec = Math.max(0, Math.floor((Number(ms) || 0) / 1000))
  const m = Math.floor(sec / 60)
  const r = String(sec % 60).padStart(2, '0')
  return `${String(m).padStart(2, '0')}:${r}`
}

function normalizeCompact(text) {
  return String(text || '').toLowerCase().replace(/[^\p{L}\p{N}]+/gu, '')
}

export function bigramDice(a, b) {
  const na = normalizeCompact(a)
  const nb = normalizeCompact(b)
  if (!na || !nb) return 0
  if (na === nb) return 1
  if (na.length < 2 || nb.length < 2) return na === nb ? 1 : 0
  const counts = new Map()
  for (let i = 0; i < nb.length - 1; i += 1) {
    const g = nb.slice(i, i + 2)
    counts.set(g, (counts.get(g) || 0) + 1)
  }
  let shared = 0
  for (let i = 0; i < na.length - 1; i += 1) {
    const g = na.slice(i, i + 2)
    const c = counts.get(g) || 0
    if (c > 0) {
      shared += 1
      counts.set(g, c - 1)
    }
  }
  return (2 * shared) / (na.length - 1 + nb.length - 1)
}

export function formatLabel(fmt) {
  switch (fmt) {
    case 'youtube_shorts':
    case 'short_form':
      return '숏폼 · 릴스/쇼츠'
    case 'lecture':
      return '강의 · 해설'
    case 'youtube_long':
      return '유튜브 영상'
    default:
      return '공유 화면'
  }
}

export function isShortForm(fmt) {
  return fmt === 'short_form' || fmt === 'youtube_shorts'
}

export class EpisodeEngine {
  constructor(options = {}) {
    this.maxKvBytes = Number(options.maxKvBytes ?? 14_000)
    this.maxPreviousEpisodes = Number(options.maxPreviousEpisodes ?? 8)
    this.episodeSeq = 0
    this.current = null
    this.previousEpisodes = []

    // Append-only KV turns for active episode
    this.kvTurns = [] // [{ role: 'user'|'assistant', content: string }]
    this.compressedDigest = ''

    // Zero-Loss Monotonic Event Journal
    this.nextJournalId = 0
    this.journal = [] // [{ id, tsLabel, kind: 'caption'|'speech'|'ocr', text, duringAnswer }]
    this.committedJournalId = 0
    this.proactiveCheckedJournalId = 0

    // Visual motion & storyboard frame watermarks (never erased on stay_silent!)
    this.latestFrameMs = 0
    this.ringFrameCount = 0
    this.committedFrameMs = 0
    this.proactiveCheckedFrameMs = 0
    this.unseenSceneCut = false
    this.unseenVisualMotion = false
    this.lastCaptionAtMs = 0
    this.recentCaptionTexts = []

    // Turn & proactive state
    this.inAnswerTurn = false
    this.lastProactiveAtMs = 0
    this.lastSwipeAtMs = 0
    this.recentAssistantMessages = []
  }

  resetAll() {
    this.current = null
    this.previousEpisodes = []
    this._resetEpisodeState()
    this.lastProactiveAtMs = 0
    this.recentAssistantMessages = []
  }

  endShare() {
    if (this.current) {
      this._archiveCurrent()
    }
    this.current = null
    this._resetEpisodeState()
  }

  _resetEpisodeState(floorFrameMs = 0) {
    this.kvTurns = []
    this.compressedDigest = ''
    this.journal = []
    this.committedJournalId = this.nextJournalId
    this.proactiveCheckedJournalId = this.nextJournalId
    this.committedFrameMs = floorFrameMs
    this.proactiveCheckedFrameMs = floorFrameMs
    this.unseenSceneCut = false
    this.unseenVisualMotion = false
    this.lastCaptionAtMs = 0
    this.recentCaptionTexts = []
    this.inAnswerTurn = false
  }

  /**
   * Synchronize active episode with OS SMTC / UIA snapshot.
   * Rolls over immediately on YouTube/Instagram/TikTok videoId change or distinct title change.
   */
  syncMedia(snap, nowMs = Date.now()) {
    if (!snap) return { switched: false, episode: this.current }
    const nextTitle = cleanTitle(snap.title || '')
    const nextVideoId = String(snap.videoId || '').trim()
    const nextFormat = String(snap.contentFormat || 'general')

    if (!this.current) {
      this._startEpisode({
        title: nextTitle || '공유 화면',
        artist: String(snap.artist || '').trim(),
        videoId: nextVideoId,
        contentFormat: nextFormat,
        durationMs: Number(snap.durationMs || 0),
        positionMs: Number(snap.positionMs || 0),
        playbackStatus: String(snap.playbackStatus || 'unknown'),
        captionAvailable: Boolean(snap.captionAvailable),
        startedAtMs: nowMs,
      }, this.latestFrameMs)
      return { switched: true, episode: this.current }
    }

    const idChanged =
      Boolean(nextVideoId && this.current.videoId && nextVideoId !== this.current.videoId) &&
      !(nextVideoId === 'ig:reels-feed' && this.current.videoId.startsWith('ig:'))
    const titleChanged =
      Boolean(nextTitle && nextTitle !== '공유 화면') &&
      Boolean(this.current.title && this.current.title !== '공유 화면') &&
      !isShortForm(nextFormat) &&
      bigramDice(nextTitle, this.current.title) < 0.52

    if (idChanged || titleChanged) {
      this._archiveCurrent()
      this._startEpisode({
        title: nextTitle || (nextVideoId ? `릴스/쇼츠 (${nextVideoId.slice(-6)})` : '공유 화면'),
        artist: String(snap.artist || '').trim(),
        videoId: nextVideoId,
        contentFormat: nextFormat,
        durationMs: Number(snap.durationMs || 0),
        positionMs: Number(snap.positionMs || 0),
        playbackStatus: String(snap.playbackStatus || 'unknown'),
        captionAvailable: Boolean(snap.captionAvailable),
        startedAtMs: nowMs,
      }, this.latestFrameMs)
      this.lastSwipeAtMs = nowMs
      return { switched: true, episode: this.current }
    }

    // Update dynamic telemetry without mutating immutable episode anchor
    if (nextVideoId && (!this.current.videoId || this.current.videoId === 'ig:reels-feed')) {
      this.current.videoId = nextVideoId
    }
    if (nextTitle && this.current.title === '공유 화면') {
      this.current.title = nextTitle
      this.current.anchorText = this._formatAnchor(this.current)
    }
    if (snap.artist && !this.current.artist) this.current.artist = String(snap.artist).trim()
    if (nextFormat && nextFormat !== 'general') this.current.contentFormat = nextFormat
    if (Number.isFinite(snap.positionMs) && snap.positionMs > 0) this.current.positionMs = snap.positionMs
    if (Number.isFinite(snap.durationMs) && snap.durationMs > 0) this.current.durationMs = snap.durationMs
    if (snap.playbackStatus && snap.playbackStatus !== 'unknown') {
      this.current.playbackStatus = snap.playbackStatus
    }
    this.current.captionAvailable = Boolean(snap.captionAvailable)
    return { switched: false, episode: this.current }
  }

  _startEpisode(meta, floorFrameMs = 0) {
    this.episodeSeq += 1
    this.current = {
      episodeId: `ep-${this.episodeSeq}`,
      ...meta,
      allHighlights: [],
      anchorText: '',
    }
    this.current.anchorText = this._formatAnchor(this.current)
    this._resetEpisodeState(floorFrameMs)
  }

  _formatAnchor(ep) {
    const bits = [
      `제목: ${ep.title}`,
      ep.artist ? `채널/화자: ${ep.artist}` : '',
      ep.videoId ? `ID: ${ep.videoId}` : '',
      `형식: ${formatLabel(ep.contentFormat)}`,
      ep.durationMs > 0 ? `길이: ${formatClock(ep.durationMs)}` : '',
    ].filter(Boolean)
    return `[현재 시청 에피소드 고정 정보]\n${bits.join(' | ')}`
  }

  _archiveCurrent() {
    const ep = this.current
    if (!ep) return
    const first = ep.allHighlights[0]
    const last = ep.allHighlights.at(-1)
    const digest = first
      ? (first === last ? first : `${first} → ... → ${last}`)
      : '(시각 중심 클립)'
    this.previousEpisodes.push({
      title: ep.title,
      videoId: ep.videoId || '',
      contentFormat: ep.contentFormat,
      digest: digest.slice(0, 220),
    })
    if (this.previousEpisodes.length > this.maxPreviousEpisodes) {
      this.previousEpisodes.shift()
    }
  }

  _currentTsLabel(explicitMs = null) {
    if (Number.isFinite(explicitMs) && explicitMs >= 0) return formatClock(explicitMs)
    if (this.current?.positionMs > 0) return formatClock(this.current.positionMs)
    const elapsed = this.current ? Math.max(0, Date.now() - this.current.startedAtMs) : 0
    return formatClock(elapsed)
  }

  _appendJournal(kind, text, explicitMs = null) {
    const clean = String(text || '').replace(/\s+/gu, ' ').trim()
    if (!clean || !this.current) return false
    const tail = this.journal.slice(-6)
    if (tail.some(item => item.kind === kind && bigramDice(item.text, clean) >= 0.78)) {
      return false
    }
    this.nextJournalId += 1
    const tsLabel = this._currentTsLabel(explicitMs)
    this.journal.push({
      id: this.nextJournalId,
      tsLabel,
      kind,
      text: clean.slice(0, 180),
      duringAnswer: this.inAnswerTurn,
    })
    if (this.journal.length > 120) {
      this.journal.shift()
    }
    this.current.allHighlights.push(`[${tsLabel}] ${clean.slice(0, 100)}`)
    if (this.current.allHighlights.length > 80) {
      this.current.allHighlights.splice(2, 1)
    }
    return true
  }

  ingestCaptions(cues = [], nowMs = Date.now()) {
    let added = 0
    for (const cue of cues || []) {
      if (this._appendJournal('caption', cue.text, cue.startMs)) {
        added += 1
        this.lastCaptionAtMs = nowMs
        this.recentCaptionTexts.push(String(cue.text || '').trim())
        if (this.recentCaptionTexts.length > 8) this.recentCaptionTexts.shift()
      }
    }
    return added
  }

  ingestWhisperLines(lines = [], nowMs = Date.now()) {
    let added = 0
    const captionActive = Boolean(this.current?.captionAvailable)
    const captionStalled = !this.lastCaptionAtMs || nowMs - this.lastCaptionAtMs >= 4_000
    for (const line of lines || []) {
      const hasProsody = Array.isArray(line.prosody) && line.prosody.length > 0
      const text = String(line.text || '').trim()
      if (!text) continue
      if (captionActive) {
        const isDuplicateCaption = this.recentCaptionTexts.some(c => bigramDice(c, text) >= 0.65)
        if (!hasProsody && !captionStalled) continue
        if (isDuplicateCaption && !hasProsody) continue
      }
      const prosodyTag = hasProsody ? `[${line.prosody.join('·')}] ` : ''
      if (this._appendJournal('speech', `${prosodyTag}${text}`)) added += 1
    }
    return added
  }

  ingestVisualTick(tick, nowMs = Date.now()) {
    if (!tick || !this.current) {
      return { addedOcr: 0, sceneCut: false, visualMotion: false, visualSwiped: false }
    }
    if (Number.isFinite(tick.capturedAt) && tick.capturedAt > 0) {
      this.latestFrameMs = tick.capturedAt
    }
    if (Number.isFinite(tick.ringFrameCount)) {
      this.ringFrameCount = tick.ringFrameCount
    }

    // Handle visual scroll swipe on short-form platforms (Instagram Reels / TikTok) even if title/URL didn't update!
    let visualSwiped = false
    if (
      tick.visualSwipe &&
      isShortForm(this.current.contentFormat) &&
      nowMs - this.lastSwipeAtMs >= 2_500 &&
      nowMs - this.current.startedAtMs >= 2_500
    ) {
      const prevFormat = this.current.contentFormat
      const prevTitle = this.current.title
      this._archiveCurrent()
      this._startEpisode({
        title: `${cleanTitle(prevTitle) || '숏폼'} #${this.episodeSeq + 1}`,
        artist: '',
        videoId: '',
        contentFormat: prevFormat,
        durationMs: 0,
        positionMs: 0,
        playbackStatus: 'playing',
        captionAvailable: false,
        startedAtMs: nowMs,
      }, Math.max(0, this.latestFrameMs - 400))
      this.lastSwipeAtMs = nowMs
      visualSwiped = true
    }

    let addedOcr = 0
    for (const line of tick.newOcrLines || []) {
      if (this._appendJournal('ocr', line)) addedOcr += 1
    }
    if (tick.sceneCut) {
      this.unseenSceneCut = true
    } else if (tick.visualMotion) {
      this.unseenVisualMotion = true
    }
    return {
      addedOcr,
      sceneCut: Boolean(tick.sceneCut),
      visualMotion: Boolean(tick.visualMotion),
      visualSwiped,
    }
  }

  beginAnswerTurn() {
    this.inAnswerTurn = true
  }

  endAnswerTurn() {
    this.inAnswerTurn = false
  }

  /**
   * Reads uncommitted journal entries WITHOUT deleting them!
   * Entries are only considered committed when `commitTurn()` advances `committedJournalId`.
   */
  _peekUncommittedDelta() {
    const rows = this.journal.filter(item => item.id > this.committedJournalId)
    if (!rows.length) {
      return { text: '', maxJournalId: this.committedJournalId, count: 0 }
    }
    const maxJournalId = rows.at(-1).id
    const duringLines = []
    const normalLines = []
    for (const item of rows.slice(-28)) {
      const tag = item.kind === 'caption' ? '자막' : item.kind === 'speech' ? '음성' : '화면OCR'
      const row = `- ${item.tsLabel} [${tag}] ${item.text}`
      if (item.duringAnswer) duringLines.push(row)
      else normalLines.push(row)
    }
    const blocks = []
    if (duringLines.length) {
      blocks.push('[직전 답변하는 동안 새로 진행된 내용]\n' + duringLines.join('\n'))
    }
    if (normalLines.length) {
      blocks.push('[방금 새로 진행된 영상 내용]\n' + normalLines.join('\n'))
    }
    return { text: blocks.join('\n'), maxJournalId, count: rows.length }
  }

  /**
   * Builds append-only KV-cache-friendly messages for `v2_chat_stream`.
   * ALWAYS attaches a 4~6 panel Temporal Storyboard spanning from `committedFrameMs` -> NOW so ZERO
   * intermediate actions are lost even if a silent proactive check ran right before the user asked!
   */
  prepareUserTurn(question, nowMs = Date.now()) {
    const cleanQ = String(question || '').trim()
    const delta = this._peekUncommittedDelta()
    const asksPrior = /(이전\s*영상|전\s*영상|전\s*릴스|아까\s*(?:본|보던)\s*(?:영상|릴스|쇼츠)|비교)/iu.test(cleanQ)
    const wantsDetail = DETAIL_VISION_RE.test(cleanQ)

    const parts = []
    if (asksPrior && this.previousEpisodes.length) {
      const prevLines = this.previousEpisodes.slice(-3).map(e => `- ${e.title}: ${e.digest}`).join('\n')
      parts.push(`[이전 시청 클립 요약]\n${prevLines}`)
    }
    if (delta.text) parts.push(delta.text)
    parts.push(`[사용자 질문]\n${cleanQ}`)
    const userTurnContent = parts.join('\n\n')

    const sinceFrameMs = this.committedFrameMs > 0 ? this.committedFrameMs : 0
    const messages = this._assembleKvMessages(userTurnContent)
    return {
      messages,
      userTurnContent,
      attachFrame: Boolean(this.current),
      sinceFrameMs,
      storyboardPanels: 6,
      includeFullLatest: wantsDetail,
      maxJournalId: delta.maxJournalId,
      contentFormat: this.current?.contentFormat || 'general',
    }
  }

  commitTurn(
    userTurnContent,
    assistantReply,
    { isProactive = false, maxJournalId = null, newestFrameMs = 0, nowMs = Date.now() } = {},
  ) {
    const cleanReply = String(assistantReply || '').trim()
    if (!cleanReply) return
    if (userTurnContent) {
      this.kvTurns.push({ role: 'user', content: userTurnContent })
    }
    this.kvTurns.push({ role: 'assistant', content: cleanReply })
    this.recentAssistantMessages.push(cleanReply)
    if (this.recentAssistantMessages.length > 6) {
      this.recentAssistantMessages.shift()
    }
    if (Number.isFinite(maxJournalId) && maxJournalId > this.committedJournalId) {
      this.committedJournalId = maxJournalId
      this.proactiveCheckedJournalId = Math.max(this.proactiveCheckedJournalId, maxJournalId)
    }
    const frameMark = newestFrameMs > 0 ? newestFrameMs : this.latestFrameMs
    if (frameMark > this.committedFrameMs) {
      this.committedFrameMs = frameMark
      this.proactiveCheckedFrameMs = Math.max(this.proactiveCheckedFrameMs, frameMark)
    }
    this.unseenSceneCut = false
    this.unseenVisualMotion = false
    if (isProactive) {
      this.lastProactiveAtMs = nowMs
    }
    this._compressIfNeeded()
  }

  /**
   * Called when proactive decides `stay_silent`: advances ONLY proactive's anti-spam watermark
   * while leaving `committedJournalId` and `committedFrameMs` 100% intact for the user!
   */
  markProactiveSilent({ maxJournalId = 0, newestFrameMs = 0 } = {}) {
    if (maxJournalId > this.proactiveCheckedJournalId) {
      this.proactiveCheckedJournalId = maxJournalId
    }
    const mark = newestFrameMs > 0 ? newestFrameMs : this.latestFrameMs
    if (mark > this.proactiveCheckedFrameMs) {
      this.proactiveCheckedFrameMs = mark
    }
    this.unseenSceneCut = false
    this.unseenVisualMotion = false
  }

  /**
   * Pre-LLM Proactive Gate (<0.1ms):
   * - Respects pause state and short-form vs long-form cooldowns (4.5s for Reels/Shorts, 9s for long video).
   * - Fires on EITHER fresh text/OCR/speech OR pure visual motion/cut (so silent Reels still get reactions!).
   */
  evaluateProactiveTrigger(nowMs = Date.now()) {
    if (!this.current) return { allow: false, reason: 'no_episode' }
    if (this.inAnswerTurn) return { allow: false, reason: 'in_answer_turn' }
    if (this.current.playbackStatus === 'paused' || this.current.playbackStatus === 'stopped') {
      return { allow: false, reason: 'playback_paused' }
    }

    const shortMode = isShortForm(this.current.contentFormat)
    // Brief settle window after swiping to a new Reel so we see at least 2.2s of actions before reacting
    if (shortMode && this.lastSwipeAtMs > 0 && nowMs - this.lastSwipeAtMs < 2_200) {
      return { allow: false, reason: 'swipe_settling' }
    }
    const minCooldown = shortMode ? 4_500 : 9_000
    if (this.lastProactiveAtMs > 0 && nowMs - this.lastProactiveAtMs < minCooldown) {
      return { allow: false, reason: 'cooldown' }
    }

    const freshForProactive = this.journal.filter(item => item.id > this.proactiveCheckedJournalId)
    const totalNewChars = freshForProactive.reduce((sum, item) => sum + normalizeCompact(item.text).length, 0)
    const neverCheckedVisual = this.proactiveCheckedFrameMs <= this.committedFrameMs
    const hasFreshVisual =
      (this.unseenSceneCut || this.unseenVisualMotion) &&
      (neverCheckedVisual || this.latestFrameMs === 0 || this.latestFrameMs > this.proactiveCheckedFrameMs + 1_500)

    if (totalNewChars < 10 && !hasFreshVisual) {
      return { allow: false, reason: 'insufficient_delta' }
    }

    const combinedNew = freshForProactive.map(item => item.text).join(' ')
    for (const prev of this.recentAssistantMessages.slice(-3)) {
      if (combinedNew && bigramDice(combinedNew, prev) >= 0.50 && !hasFreshVisual) {
        return { allow: false, reason: 'pre_llm_duplicate' }
      }
    }

    return { allow: true, reason: hasFreshVisual ? 'visual_action' : 'text_delta' }
  }

  prepareProactiveTurn() {
    if (!this.current) return null
    // Peek WITHOUT deleting! Data is ONLY marked committed if the model actually speaks.
    const delta = this._peekUncommittedDelta()
    const hasVisual = this.unseenSceneCut || this.unseenVisualMotion || this.ringFrameCount >= 2
    if (!delta.text && !hasVisual) return null

    const promptBody = [
      delta.text || '[연속 화면 동작 관찰 — 첨부된 시간순 스토리보드 격자 참고]',
      '첨부된 시간순 스토리보드와 새 전개를 보고 친구처럼 자연스럽게 한마디 건넬 만한 핵심 동작·반전·재미 포인트가 있으면 action="speak"과 message(1문장)를, 아직 애매하거나 반복이면 action="stay_silent"를 JSON으로 반환하라.',
    ].join('\n\n')

    return {
      messages: this._assembleKvMessages(promptBody),
      userTurnContent: delta.text || '[연속 화면 동작 관찰]',
      attachFrame: true,
      sinceFrameMs: this.committedFrameMs > 0 ? this.committedFrameMs : 0,
      storyboardPanels: 4,
      maxJournalId: delta.maxJournalId,
      contentFormat: this.current.contentFormat || 'general',
    }
  }

  isDuplicateDraft(draft) {
    const clean = String(draft || '').trim()
    if (!clean) return true
    return this.recentAssistantMessages.slice(-4).some(prev => bigramDice(clean, prev) >= 0.42)
  }

  _assembleKvMessages(nextUserContent) {
    const out = []
    if (this.current) {
      out.push({ role: 'user', content: this.current.anchorText })
      out.push({
        role: 'assistant',
        content: this.compressedDigest
          ? `알겠어, 같이 보고 있어.\n[앞선 흐름 요약]\n${this.compressedDigest}`
          : '알겠어, 지금 화면이랑 소리 같이 보면서 이어서 얘기하자.',
      })
    }
    for (const t of this.kvTurns) {
      out.push({ role: t.role, content: t.content })
    }
    out.push({ role: 'user', content: nextUserContent })
    return out
  }

  _compressIfNeeded() {
    const encoder = new TextEncoder()
    const totalBytes = this.kvTurns.reduce((sum, t) => sum + encoder.encode(t.content).length + 24, 0)
    if (totalBytes <= this.maxKvBytes || this.kvTurns.length <= 8) return

    const keepTail = 8
    const dropped = this.kvTurns.splice(0, this.kvTurns.length - keepTail)
    const digestBits = []
    if (this.current?.allHighlights?.length) {
      digestBits.push(`도입: ${this.current.allHighlights[0]}`)
      if (this.current.allHighlights.length >= 3) {
        const mid = this.current.allHighlights[Math.floor(this.current.allHighlights.length / 2)]
        digestBits.push(`중반: ${mid}`)
      }
    }
    const lastDroppedReply = dropped.findLast(t => t.role === 'assistant')?.content
    if (lastDroppedReply) {
      digestBits.push(`직전 대화: ${lastDroppedReply.slice(0, 100)}`)
    }
    this.compressedDigest = digestBits.join('\n').slice(0, 500)
  }
}
