/**
 * AIRI Companion v2 — Lean Dialogue-First Episode Engine.
 *
 * Principles (Zero extra LLM background jobs, Zero log-dump pollution in chat history):
 * 1. Pure Human Dialogue History (`recentTurns`): stores ONLY what the user and AIRI actually said
 *    (no fake banmal first turn, no `- 00:12 [화면OCR]` telemetry walls baked into prior turns).
 * 2. 0ms CPU Context Window: keeps the video's opening 3 lines + recent ~90s clean lines in plain text
 *    attached ONLY to the active turn so the model stays grounded without turning into a log reporter.
 * 3. Smart Conditional Vision: attaches 1280px full-window frame ONLY on visual questions, silent/UI
 *    screens without captions/speech, or non-rebuttal scene cuts — never hijacks user corrections!
 * 4. Restrained Proactive Gate: 10s (short clips <=75s) / 20s (normal videos) cooldown + incomplete-clause
 *    filter + strong `[SILENT]` default.
 */

const BROWSER_SUFFIX_RE = /\s*(?:[-–—|·]\s*(?:YouTube|Google Chrome|Microsoft\u200b?\s*Edge|Chrome|Edge|Whale|Naver Whale|Brave|Firefox|Opera|VLC media player|PotPlayer|팟플레이어))+\s*$/iu
const LEADING_BADGE_RE = /^\(\d+\)\s*/u

const VISUAL_QUERY_RE = /(화면|보여|보이|저거|이거|저\s*사람|저분|쟤|누구|캐릭터|표정|글자|닉네임|제목|숫자|표\b|그래프|차트|코드|색깔|색이|그림|장면|왼쪽|오른쪽|위에|아래|밑에|어디|뭐라|읽어|생겼)/iu
const REBUTTAL_OR_FOLLOWUP_RE = /(아니라|아니잖아|맞잖아|그게\s*아니고|내\s*말은|말이잖아|틀렸|그\s*뜻이|왜\s*그렇게|방금\s*네가|아까\s*말한)/iu
const BROKEN_JAMO_RE = /[ㄱ-ㅎㅏ-ㅣ]{2,}|[\u3131-\u3163][가-힣][\u3131-\u3163]/u
const DANGLING_ENDING_RE = /(?:하지만|그런데|그리고|그래서|다만|또한|[이가은는을를의에과와도만])$/u
const TRANSITION_FILLER_RE = /^(?:다음으로\s*살펴볼|이어서\s*(?:다음|살펴볼)|다음\s*(?:챕터|사례|이야기)에서는?|이번\s*(?:챕터|순서)에서는|그럼\s*다음으로)/u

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

function hasGarbledHangulSyllable(text) {
  for (const ch of text) {
    const code = ch.codePointAt(0)
    if (code >= 0xac00 && code <= 0xd7a3) {
      const coda = (code - 0xac00) % 28
      // Rare double-final codas ㄽ(13), ㄾ(14), ㄿ(15) almost exclusively indicate OCR corruption outside 외곬/핥/읊
      if ((coda === 13 || coda === 14 || coda === 15) && !'곬핥읊'.includes(ch)) {
        return true
      }
    }
  }
  return false
}

export function isCleanReadableLine(text, kind = 'caption') {
  const s = String(text || '').trim()
  if (!s) return false
  const compact = normalizeCompact(s)
  if (compact.length < 2) return false
  if (kind === 'ocr') {
    if (compact.length < 3) return false
    // Filter garbled OCR lines with stray jamo or corrupted Hangul syllables (e.g. "44빼그넖")
    if (BROKEN_JAMO_RE.test(s) || hasGarbledHangulSyllable(s)) return false
    const weirdSymbols = s.replace(/[\p{L}\p{N}\s.,?!'"():;%~+\-/·@#&]/gu, '')
    if (weirdSymbols.length >= 2 && weirdSymbols.length / s.length > 0.18) return false
  }
  return true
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

export function formatLabel() {
  return '실시간 공유'
}

export class EpisodeEngine {
  constructor(options = {}) {
    this.maxRecentTurns = Number(options.maxRecentTurns ?? 10) // 5 pure user+assistant pairs
    this.shortProactiveCooldownMs = Number(options.shortProactiveCooldownMs ?? 10_000)
    this.normalProactiveCooldownMs = Number(options.normalProactiveCooldownMs ?? 20_000)
    this.maxPreviousEpisodes = Number(options.maxPreviousEpisodes ?? 6)

    this.episodeSeq = 0
    this.current = null
    this.previousEpisodes = []

    // Pure human dialogue ONLY (never polluted with raw caption/OCR log dumps!)
    this.recentTurns = [] // [{ role: 'user'|'assistant', content: string }]

    // 0ms CPU Context Memory: opening 3 lines + rolling recent lines
    this.openingLines = [] // up to 3 clean opening lines
    this.nextJournalId = 0
    this.journal = [] // [{ id, atMs, kind: 'caption'|'speech'|'ocr', text, duringAnswer }]
    this.committedJournalId = 0
    this.proactiveCheckedJournalId = 0

    // Visual & timing watermarks
    this.latestFrameMs = 0
    this.committedFrameMs = 0
    this.proactiveCheckedFrameMs = 0
    this.unseenSceneCut = false
    this.unseenVisualMotion = false
    this.lastCaptionAtMs = 0
    this.recentCaptionTexts = []

    this.inAnswerTurn = false
    this.lastProactiveAtMs = 0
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
    this.recentTurns = []
    this.openingLines = []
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

  syncMedia(snap, nowMs = Date.now()) {
    if (!snap) return { switched: false, episode: this.current }
    const nextTitle = cleanTitle(snap.title || '')
    const nextVideoId = String(snap.videoId || '').trim()

    if (!this.current) {
      this._startEpisode({
        title: nextTitle || '공유 화면',
        artist: String(snap.artist || '').trim(),
        videoId: nextVideoId,
        durationMs: Number(snap.durationMs || 0),
        positionMs: Number(snap.positionMs || 0),
        playbackStatus: String(snap.playbackStatus || 'unknown'),
        captionAvailable: Boolean(snap.captionAvailable),
        startedAtMs: nowMs,
      }, this.latestFrameMs)
      return { switched: true, episode: this.current }
    }

    const idChanged = Boolean(nextVideoId && this.current.videoId && nextVideoId !== this.current.videoId)
    const titleChanged =
      Boolean(nextTitle && nextTitle !== '공유 화면') &&
      Boolean(this.current.title && this.current.title !== '공유 화면') &&
      bigramDice(nextTitle, this.current.title) < 0.45

    if (idChanged || titleChanged) {
      this._archiveCurrent()
      this._startEpisode({
        title: nextTitle || '공유 화면',
        artist: String(snap.artist || '').trim(),
        videoId: nextVideoId,
        durationMs: Number(snap.durationMs || 0),
        positionMs: Number(snap.positionMs || 0),
        playbackStatus: String(snap.playbackStatus || 'unknown'),
        captionAvailable: Boolean(snap.captionAvailable),
        startedAtMs: nowMs,
      }, this.latestFrameMs)
      return { switched: true, episode: this.current }
    }

    if (nextVideoId && !this.current.videoId) this.current.videoId = nextVideoId
    if (nextTitle && this.current.title === '공유 화면') {
      this.current.title = nextTitle
    }
    if (snap.artist && !this.current.artist) this.current.artist = String(snap.artist).trim()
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
    }
    this._resetEpisodeState(floorFrameMs)
  }

  _archiveCurrent() {
    const ep = this.current
    if (!ep) return
    const first = this.openingLines[0] || this.journal[0]?.text || ''
    const last = this.journal.at(-1)?.text || ''
    const digest = first
      ? (first === last || !last ? first : `${first} → ${last}`)
      : '(화면 공유)'
    this.previousEpisodes.push({
      title: ep.title,
      digest: digest.slice(0, 180),
    })
    if (this.previousEpisodes.length > this.maxPreviousEpisodes) {
      this.previousEpisodes.shift()
    }
  }

  _appendJournal(kind, text, nowMs = Date.now()) {
    const clean = String(text || '').replace(/\s+/gu, ' ').trim()
    if (!this.current || !isCleanReadableLine(clean, kind)) return false
    const tail = this.journal.slice(-6)
    if (tail.some(item => bigramDice(item.text, clean) >= 0.76)) {
      return false
    }
    this.nextJournalId += 1
    this.journal.push({
      id: this.nextJournalId,
      atMs: nowMs,
      kind,
      text: clean.slice(0, 160),
      duringAnswer: this.inAnswerTurn,
    })
    if ((kind === 'caption' || kind === 'speech') && this.openingLines.length < 3) {
      this.openingLines.push(clean.slice(0, 120))
    }
    // Keep roughly last ~2 minutes of lines (max 48 clean lines)
    if (this.journal.length > 48) {
      this.journal.shift()
    }
    return true
  }

  ingestCaptions(cues = [], nowMs = Date.now()) {
    let added = 0
    for (const cue of cues || []) {
      if (this._appendJournal('caption', cue.text, nowMs)) {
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
      const prosodyTag = hasProsody ? `(${line.prosody.join(',')}) ` : ''
      if (this._appendJournal('speech', `${prosodyTag}${text}`, nowMs)) added += 1
    }
    return added
  }

  ingestVisualTick(tick, nowMs = Date.now()) {
    if (!tick || !this.current) {
      return { addedOcr: 0, sceneCut: false, visualMotion: false }
    }
    if (Number.isFinite(tick.capturedAt) && tick.capturedAt > 0) {
      this.latestFrameMs = tick.capturedAt
    }
    let addedOcr = 0
    // When clean official captions are actively flowing, avoid dumping noisy redundant screen OCR
    const skipRedundantOcr = Boolean(this.current.captionAvailable && nowMs - this.lastCaptionAtMs < 3_500)
    if (!skipRedundantOcr) {
      for (const line of tick.newOcrLines || []) {
        if (this._appendJournal('ocr', line, nowMs)) addedOcr += 1
      }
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
    }
  }

  beginAnswerTurn() {
    this.inAnswerTurn = true
  }

  endAnswerTurn() {
    this.inAnswerTurn = false
  }

  /**
   * Builds a clean, plain-Korean background context note (NO `- 00:12 [화면OCR]` telemetry formatting!)
   * strictly for the current turn. Never persisted into `recentTurns`!
   */
  _buildCurrentContextWindow(nowMs = Date.now()) {
    if (!this.current) return { note: '', maxJournalId: this.committedJournalId }
    const headerBits = [
      this.current.title ? `영상: ${this.current.title}` : '',
      this.current.artist ? `채널: ${this.current.artist}` : '',
    ].filter(Boolean)

    // Recent ~90s of clean lines + any uncommitted lines
    const cutoffMs = nowMs - 95_000
    const recentRows = this.journal
      .filter(item => item.atMs >= cutoffMs || item.id > this.committedJournalId)
      .slice(-14)
    const maxJournalId = this.journal.length ? this.journal.at(-1).id : this.committedJournalId

    const sections = []
    if (headerBits.length) sections.push(headerBits.join(' · '))
    if (this.openingLines.length && this.journal.length > 10) {
      sections.push(`도입부 요지: ${this.openingLines.join(' / ')}`)
    }
    const during = recentRows.filter(r => r.duringAnswer && r.id > this.committedJournalId)
    const main = recentRows.filter(r => !(r.duringAnswer && r.id > this.committedJournalId))
    if (main.length) {
      sections.push(`최근 흐름: ${main.map(r => r.text).join(' / ')}`)
    }
    if (during.length) {
      sections.push(`직전 답변 중 지나간 대사: ${during.map(r => r.text).join(' / ')}`)
    }
    return {
      note: sections.join('\n'),
      maxJournalId,
    }
  }

  /**
   * Smart Conditional Vision:
   * - Attaches 1280px image ONLY when the user asks about the screen, OR when there is little/no spoken
   *   transcript (silent video/UI/code/anime without captions), OR on a fresh scene cut (UNLESS the user
   *   is directly correcting/debating AIRI's previous sentence!).
   */
  decideUserImageAttachment(question) {
    if (!this.current) return { attachFrame: false, attachPair: false }
    const q = String(question || '').trim()
    const isVisualQ = VISUAL_QUERY_RE.test(q)
    const isRebuttal = REBUTTAL_OR_FOLLOWUP_RE.test(q)
    const spokenCount = this.journal.filter(r => r.kind === 'caption' || r.kind === 'speech').length

    if (isVisualQ) {
      return { attachFrame: true, attachPair: Boolean(this.unseenSceneCut) }
    }
    // Never hijack a user correction/debate with a newly flashed background frame!
    if (isRebuttal && spokenCount >= 2) {
      return { attachFrame: false, attachPair: false }
    }
    // Silent video / UI / anime without captions -> needs eyes!
    if (spokenCount < 2) {
      return { attachFrame: true, attachPair: false }
    }
    if (this.unseenSceneCut && !isRebuttal && this.recentTurns.length === 0) {
      return { attachFrame: true, attachPair: false }
    }
    return { attachFrame: false, attachPair: false }
  }

  _assembleMessages(finalUserContent) {
    const out = []
    for (const t of this.recentTurns) {
      out.push({ role: t.role, content: t.content })
    }
    // Ensure strict user/assistant alternation before appending final user message
    if (out.length && out.at(-1).role === 'user') {
      out.pop()
    }
    out.push({ role: 'user', content: finalUserContent })
    return out
  }

  prepareUserTurn(question, nowMs = Date.now()) {
    const cleanQ = String(question || '').trim()
    const ctx = this._buildCurrentContextWindow(nowMs)
    const vision = this.decideUserImageAttachment(cleanQ)
    const asksPrior = /(이전\s*영상|전\s*영상|아까\s*보던\s*영상)/iu.test(cleanQ)

    const blocks = []
    if (asksPrior && this.previousEpisodes.length) {
      blocks.push(
        '[이전 영상 참고]\n' +
        this.previousEpisodes.slice(-2).map(e => `- ${e.title}: ${e.digest}`).join('\n'),
      )
    }
    if (ctx.note) {
      blocks.push(`[참고 배경 — 요약·낭독하지 말고 대화 맥락으로만 활용]\n${ctx.note}`)
    }
    blocks.push(`사용자: ${cleanQ}`)
    const promptContent = blocks.join('\n\n')

    return {
      messages: this._assembleMessages(promptContent),
      // Store ONLY pure human utterance in history — never the context dump!
      cleanUserUtterance: cleanQ,
      attachFrame: vision.attachFrame,
      sinceFrameMs: this.committedFrameMs,
      attachPair: vision.attachPair,
      maxJournalId: ctx.maxJournalId,
      nowMs,
    }
  }

  commitTurn(
    cleanUserUtterance,
    assistantReply,
    { isProactive = false, maxJournalId = null, newestFrameMs = 0, nowMs = Date.now() } = {},
  ) {
    const cleanReply = String(assistantReply || '').trim()
    if (!cleanReply) return

    if (isProactive) {
      // Tone-neutral minimal placeholder keeps strict user/assistant alternation without fake banmal or log dumps
      if (!this.recentTurns.length || this.recentTurns.at(-1).role === 'assistant') {
        this.recentTurns.push({ role: 'user', content: '(함께 시청 중)' })
      }
      this.recentTurns.push({ role: 'assistant', content: cleanReply })
      this.lastProactiveAtMs = nowMs
    } else {
      const userLine = String(cleanUserUtterance || '').trim()
      if (userLine) {
        if (this.recentTurns.length && this.recentTurns.at(-1).role === 'user') {
          this.recentTurns.pop()
        }
        this.recentTurns.push({ role: 'user', content: userLine })
      }
      this.recentTurns.push({ role: 'assistant', content: cleanReply })
    }

    while (this.recentTurns.length > this.maxRecentTurns) {
      this.recentTurns.splice(0, 2)
    }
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
  }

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

  _activeCooldownMs() {
    const dur = Number(this.current?.durationMs || 0)
    return dur > 0 && dur <= 75_000 ? this.shortProactiveCooldownMs : this.normalProactiveCooldownMs
  }

  evaluateProactiveTrigger(nowMs = Date.now()) {
    if (!this.current) return { allow: false, reason: 'no_episode' }
    if (this.inAnswerTurn) return { allow: false, reason: 'in_answer_turn' }
    if (this.current.playbackStatus === 'paused' || this.current.playbackStatus === 'stopped') {
      return { allow: false, reason: 'playback_paused' }
    }
    if (this.lastProactiveAtMs > 0 && nowMs - this.lastProactiveAtMs < this._activeCooldownMs()) {
      return { allow: false, reason: 'cooldown' }
    }

    const fresh = this.journal.filter(item => item.id > this.proactiveCheckedJournalId)
    const totalNewChars = fresh.reduce((sum, item) => sum + normalizeCompact(item.text).length, 0)
    const spokenCount = this.journal.filter(r => r.kind === 'caption' || r.kind === 'speech').length
    const hasFreshVisualOnly =
      spokenCount === 0 &&
      this.unseenSceneCut &&
      (this.latestFrameMs === 0 || this.latestFrameMs > this.proactiveCheckedFrameMs + 4_000)

    if (totalNewChars < 18 && !hasFreshVisualOnly) {
      return { allow: false, reason: 'insufficient_delta' }
    }

    // Don't interrupt mid-clause while captions are still streaming a half-finished sentence!
    const lastText = fresh.at(-1)?.text || ''
    if (fresh.length && DANGLING_ENDING_RE.test(lastText) && nowMs - this.lastCaptionAtMs < 2_500) {
      return { allow: false, reason: 'incomplete_clause' }
    }

    // 0ms CPU Transition Gate: don't burn GPU slot or chatter on chapter announcements ("다음으로 살펴볼...", "이어서 다음 챕터...")
    if (fresh.length <= 2 && TRANSITION_FILLER_RE.test(lastText)) {
      this.proactiveCheckedJournalId = fresh.at(-1).id
      return { allow: false, reason: 'transition_filler' }
    }

    const combinedNew = fresh.map(item => item.text).join(' ')
    for (const prev of this.recentAssistantMessages.slice(-3)) {
      if (combinedNew && bigramDice(combinedNew, prev) >= 0.45) {
        return { allow: false, reason: 'pre_llm_duplicate' }
      }
    }
    return { allow: true, reason: hasFreshVisualOnly ? 'visual_cut' : 'speech_delta' }
  }

  prepareProactiveTurn(nowMs = Date.now()) {
    if (!this.current) return null
    const fresh = this.journal.filter(item => item.id > this.proactiveCheckedJournalId).slice(-6)
    const spokenCount = this.journal.filter(r => r.kind === 'caption' || r.kind === 'speech').length
    const attachFrame = Boolean(spokenCount === 0 || this.unseenSceneCut)
    if (!fresh.length && !attachFrame) return null

    const maxJournalId = fresh.length ? fresh.at(-1).id : this.proactiveCheckedJournalId
    const snippet = fresh.length
      ? `방금 나온 대사: ${fresh.map(r => r.text).join(' / ')}`
      : '(대사 없는 장면 전환)'

    const promptBody = [
      this.current.title ? `영상: ${this.current.title}` : '',
      snippet,
      '지시: 기본값은 침묵([SILENT])이다. 챕터 전환 안내("다음으로 살펴볼~", "이어서~", "알아보겠습니다")나 평범한 배경 설명·정보 나열이면 무조건 [SILENT]만 출력하고 즉시 끝내라. 진짜 웃기거나 황당하거나 결정적 반전인 순간일 때만 이모지와 해설체("화면에는/설명하고 있네") 없이 담백한 구어체 1문장(35자 내외)으로 반응해라.',
    ].filter(Boolean).join('\n\n')

    return {
      messages: this._assembleMessages(promptBody),
      attachFrame,
      sinceFrameMs: this.committedFrameMs,
      maxJournalId,
      nowMs,
    }
  }

  isDuplicateDraft(draft) {
    const clean = String(draft || '').trim()
    if (!clean) return true
    return this.recentAssistantMessages.slice(-4).some(prev => bigramDice(clean, prev) >= 0.40)
  }
}
