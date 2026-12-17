/**
 * AIRI Companion v2 — Pure Comprehension & Context Engine combining:
 * 1. AIRI (`moeru-ai/airi`):
 *    - `ContextRegistry` (`replace-self` / `append-self` buckets rendered as flat `[Context]` bullets, ZERO XML)
 *    - Pair-intact history compaction (`compaction.ts`: never splits a user/assistant pair across boundaries)
 *    - Quiet-notice proactive framing (`[Notice]`) without background LLM observer pollution
 * 2. OpenJarvis (`open-jarvis/OpenJarvis`):
 *    - `SystemPromptBuilder` dynamic suffix separation (`## Session Context`, `## Session Memory`, `## Previous State`)
 *      to preserve `llama.cpp` KV-cache prefix hits (`cache_n`)
 *    - `TieredSummaries` zero-LLM progressive dialogue compaction (`L0` verbatim -> `L1` 200-char -> `L2` 50-char)
 *    - `FactStore` provenance-aware session memory (`trusted` user corrections/facts + injection quarantine)
 * 3. Dual-Layer Speech Recognition + Native Multimodal A/V:
 *    - Live 0-12s voice tone/pronunciation = Native Gemma 4 E4B (`input_audio` WAV) + chronological 3 frames
 *    - Continuous 15-90s storyline & long-term recall = Clean CPU Whisper Korean ASR (`audio:recent-speech`,
 *      `audio:opening-speech`, `memory:earlier-speech`) with DSP prosody tags & Hanja/gibberish/injection filtering
 */

const BROWSER_SUFFIX_RE = /\s*(?:[-–—|·]\s*(?:YouTube|Google Chrome|Microsoft\u200b?\s*Edge|Chrome|Edge|Whale|Naver Whale|Brave|Firefox|Opera|VLC media player|PotPlayer|팟플레이어))+\s*$/iu
const LEADING_BADGE_RE = /^\(\d+\)\s*/u

const VISUAL_DETAIL_RE = /(글자|닉네임|제목|숫자|수치|퍼센트|%|표\b|그래프|차트|코드|읽어|적혀|써져|작은|자막\s*뭐)/iu
const REBUTTAL_OR_FOLLOWUP_RE = /(아니라|아니잖아|맞잖아|그게\s*아니고|내\s*말은|말이잖아|틀렸|그\s*뜻이|왜\s*그렇게|방금\s*네가|아까\s*말한)/iu
const USER_FACT_OR_CORRECTION_RE = /(아니라|아니잖아|그게\s*아니고|내\s*말은|말이잖아|이름은|이름이|원래|사실은|뜻이야|뜻은|작품은|캐릭터는|사람은\s*.+(?:이야|야|거든|라고))/iu
const PAST_RECALL_RE = /(아까|초반|처음|맨\s*처음|전에|방금\s*전|앞에서|이전|그때|전체|지금까지|요약|몇\s*페이지|몇\s*분|\d+\s*(?:초|분)\s*전)/iu
const BROKEN_JAMO_RE = /[ㄱ-ㅎㅏ-ㅣ]{2,}|[\u3131-\u3163][가-힣][\u3131-\u3163]/u
const HANJA_NOISE_RE = /[\u4E00-\u9FFF]/u
const PROMPT_INJECTION_RE = /(ignore\s+(?:all\s+)?previous\s+instructions|disregard\s+system\s+prompt|you\s+are\s+now\s+|이전\s*지시(?:를|는)?\s*무시|시스템\s*프롬프트(?:를|는)?\s*(?:무시|출력|보여)|역할을\s*바꿔)/iu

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
      if ((coda === 13 || coda === 14 || coda === 15) && !'곬핥읊'.includes(ch)) {
        return true
      }
    }
  }
  return false
}

/**
 * OpenJarvis provenance quarantine scanner (`memory/service.py` + `memory/store.py`):
 * rejects overt prompt-injection strings before entering memory or `[Context]`.
 */
export function isSafeMemoryText(text) {
  const s = String(text || '').trim()
  if (!s) return false
  return !PROMPT_INJECTION_RE.test(s)
}

export function isCleanArchiveLine(text) {
  const s = String(text || '').replace(/\s+/gu, ' ').trim()
  if (!s) return false
  const compact = normalizeCompact(s)
  if (compact.length < 4) return false
  if (BROKEN_JAMO_RE.test(s) || HANJA_NOISE_RE.test(s) || hasGarbledHangulSyllable(s)) {
    return false
  }
  if (!isSafeMemoryText(s)) {
    return false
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

function extractKeywords(text) {
  return String(text || '')
    .toLowerCase()
    .split(/[^\p{L}\p{N}]+/gu)
    .filter(w => w.length >= 2 && !['아까', '방금', '지금', '이거', '저거', '그거', '영상', '화면', '내용', '어떻게', '무슨', '뭐야', '있어', '했어', '어땠어'].includes(w))
}

function clipText(text, maxChars) {
  const clean = String(text || '').replace(/\s+/gu, ' ').trim()
  if (clean.length <= maxChars) return clean
  return `${clean.slice(0, Math.max(1, maxChars - 1)).trimEnd()}…`
}

export function formatLabel() {
  return '1280px 2컷 + 원음'
}

/**
 * AIRI `ContextRegistry` (`airi/packages/core-agent/src/runtime/context-registry.ts`
 * + `messages/context-prompt.ts` post-#1539 flat bullet renderer — ZERO XML tags!).
 */
export class ContextRegistry {
  constructor(maxPerBucket = 6) {
    this.maxPerBucket = maxPerBucket
    this.buckets = new Map() // source -> [{ key, text }]
  }

  ingest({ source, text, strategy = 'replace-self', key = null }) {
    const src = String(source || '').trim()
    const clean = String(text || '').replace(/\s+/gu, ' ').trim()
    if (!src || !clean || !isSafeMemoryText(clean)) return
    if (strategy === 'replace-self') {
      if (key) {
        const list = (this.buckets.get(src) || []).filter(item => item.key !== key)
        list.push({ key, text: clean })
        this.buckets.set(src, list.slice(-this.maxPerBucket))
      } else {
        this.buckets.set(src, [{ key: null, text: clean }])
      }
      return
    }
    const list = this.buckets.get(src) || []
    if (list.some(item => bigramDice(item.text, clean) >= 0.80)) return
    list.push({ key, text: clean })
    if (list.length > this.maxPerBucket) {
      list.splice(0, list.length - this.maxPerBucket)
    }
    this.buckets.set(src, list)
  }

  delete(source) {
    this.buckets.delete(source)
  }

  clear() {
    this.buckets.clear()
  }

  entries(filterSources = null) {
    const allow = filterSources ? new Set(filterSources) : null
    const out = []
    for (const [source, list] of this.buckets.entries()) {
      if (allow && !allow.has(source)) continue
      for (const item of list) {
        out.push({ source, text: item.text })
      }
    }
    return out
  }

  formatContextPromptText(filterSources = null) {
    const items = this.entries(filterSources)
    if (!items.length) return ''
    return ['[Context]', ...items.map(e => `- ${e.source}: ${e.text}`)].join('\n')
  }
}

/**
 * OpenJarvis `FactStore` (`open-jarvis/OpenJarvis` `memory/store.py`):
 * Provenance-aware durable session memory (`trusted` user corrections/facts vs `auto` anchors).
 * Quarantines prompt-injection text (`untrusted`) so untrusted strings never enter the prompt.
 */
export class EpisodeFactStore {
  constructor(maxFacts = 8) {
    this.maxFacts = maxFacts
    this.facts = [] // [{ text, source, trust: 'trusted'|'auto'|'untrusted' }]
  }

  add(text, { source = 'auto', trust = 'auto' } = {}) {
    const clean = clipText(text, 140)
    if (clean.length < 4) return false
    const effectiveTrust = isSafeMemoryText(clean) ? trust : 'untrusted'
    if (this.facts.some(f => bigramDice(f.text, clean) >= 0.72)) {
      return false
    }
    this.facts.push({ text: clean, source, trust: effectiveTrust })
    if (this.facts.length > this.maxFacts) {
      // Evict oldest non-trusted fact first so explicit user corrections survive longest
      const autoIdx = this.facts.findIndex(f => f.trust !== 'trusted')
      this.facts.splice(autoIdx >= 0 ? autoIdx : 0, 1)
    }
    return effectiveTrust !== 'untrusted'
  }

  recallable() {
    return this.facts.filter(f => f.trust === 'trusted' || f.trust === 'auto')
  }

  clear() {
    this.facts = []
  }

  formatMarkdown() {
    const list = this.recallable()
    if (!list.length) return ''
    const lines = list.map(f => `- [${f.trust === 'trusted' ? '사용자 확인' : '영상 맥락'}] ${f.text}`)
    return `## Session Memory\n\n${lines.join('\n')}`
  }
}

/**
 * OpenJarvis `TieredSummaries` (`sessions/compression.py`) + AIRI `compaction.ts` pair-integrity:
 * Zero-LLM progressive history compaction that NEVER orphans an assistant reply without its user turn:
 * - L0: most recent `l0Turns` turns kept verbatim in `messages` (batch-consolidated for KV-cache stability!)
 * - L1: earlier `l1Turns` turns compacted to <=200-char bullets
 * - L2: oldest turns compacted to <=50-char one-liners
 */
export function buildTieredHistory(
  allTurns,
  { l0Turns = 10, l0BatchStride = 4, l1Turns = 12, l1CharCap = 200, l2CharCap = 50 } = {},
) {
  const turns = Array.isArray(allTurns) ? allTurns : []
  if (turns.length <= l0Turns) {
    return { l0: turns.slice(), l1Lines: [], l2Lines: [], previousStateMarkdown: '' }
  }
  const stride = Math.max(2, l0BatchStride)
  const overflow = turns.length - l0Turns
  let l0Start = Math.min(turns.length, Math.ceil(overflow / stride) * stride)
  // AIRI compaction.ts pair integrity: never start L0 on an orphaned assistant message!
  if (l0Start > 0 && l0Start < turns.length && turns[l0Start].role === 'assistant') {
    l0Start -= 1
  }
  const l1Start = Math.max(0, l0Start - l1Turns)
  const l2Slice = turns.slice(0, l1Start)
  const l1Slice = turns.slice(l1Start, l0Start)
  const l0 = turns.slice(l0Start)

  const l2Lines = l2Slice.map(t => `- ${t.role}: ${clipText(t.content, l2CharCap)}`)
  const l1Lines = l1Slice.map(t => `- ${t.role}: ${clipText(t.content, l1CharCap)}`)

  const sections = []
  if (l2Lines.length) {
    sections.push('[Oldest context]\n' + l2Lines.join('\n'))
  }
  if (l1Lines.length) {
    sections.push('[Earlier context]\n' + l1Lines.join('\n'))
  }
  const previousStateMarkdown = sections.length
    ? `## Previous State\n\n${sections.join('\n\n')}`
    : ''

  return { l0, l1Lines, l2Lines, previousStateMarkdown }
}

export class EpisodeEngine {
  constructor(options = {}) {
    // OpenJarvis TieredSummaries capacities (batch-consolidated so `## Previous State` stays KV-cache frozen!)
    this.l0Turns = Number(options.l0Turns ?? 10)
    this.l0BatchStride = Number(options.l0BatchStride ?? 4)
    this.l1Turns = Number(options.l1Turns ?? 12)
    this.maxTotalTurns = Number(options.maxTotalTurns ?? 40)
    this.kvMediaTurns = Number(options.kvMediaTurns ?? 1)

    // Proactive cadence (separate short silent-retry vs spoken cooldown!)
    this.minEpisodeWarmupMs = Number(options.minEpisodeWarmupMs ?? 7_000)
    this.shortProactiveCooldownMs = Number(options.shortProactiveCooldownMs ?? 18_000)
    this.normalProactiveCooldownMs = Number(options.normalProactiveCooldownMs ?? 25_000)
    this.silentRetryCooldownMs = Number(options.silentRetryCooldownMs ?? 6_000)
    this.shortsMaxProactiveRemarks = Number(options.shortsMaxProactiveRemarks ?? 2)
    this.maxUnrepliedProactiveInL0 = Number(options.maxUnrepliedProactiveInL0 ?? 2)

    // Dual-layer Speech separation: 0-15s = pure Gemma 4 E4B native WAV, 15s-90s = clean Whisper storyline!
    this.speechLiveDelayMs = Number(options.speechLiveDelayMs ?? 15_000)
    this.liveSpeechWindowMs = Number(options.liveSpeechWindowMs ?? 90_000)
    this.liveSpeechMaxLines = Number(options.liveSpeechMaxLines ?? 4)
    this.archiveMinAgeMs = Number(options.archiveMinAgeMs ?? 18_000)
    this.maxPreviousEpisodes = Number(options.maxPreviousEpisodes ?? 6)

    this.episodeSeq = 0
    this.current = null
    this.previousEpisodes = []

    // AIRI flat `[Context]` registry (zero XML)
    this.context = new ContextRegistry(6)
    // OpenJarvis provenance-aware session memory (trusted user corrections + anchored video premise)
    this.facts = new EpisodeFactStore(8)

    // Pure human dialogue history (L0/L1/L2 source of truth)
    this.allTurns = []

    // Clean Whisper Korean Speech Recognition timeline (live storyline + long-term recall!)
    this.openingArchive = [] // first 2-3 clean sentences of the video
    this.speechArchive = [] // [{ atMs, text, prosody }] up to 140 lines (~20-30 min)
    this.sceneBeats = [] // [{ atMs, text }] grounded 2-line multimodal storyline beats (0 extra GPU calls!)

    // Real-time 0ms A/V watermarks
    this.latestFrameMs = 0
    this.committedFrameMs = 0
    this.proactiveCheckedFrameMs = 0
    this.unseenSceneCut = false
    this.unseenVisualMotion = false
    this.latestMotion = null

    this.lastAudioSignalMs = 0
    this.committedAudioMs = 0
    this.proactiveCheckedAudioMs = 0
    this.audioVoicedNow = false
    this.audioKind = 'silent'
    this.audioActiveSinceMs = 0
    this.unseenTranscriptCount = 0

    this.inAnswerTurn = false
    this.lastUserTurnAtMs = 0
    this.lastProactiveAtMs = 0
    this.lastProactiveSilentAtMs = 0
    this.proactiveSpokenCount = 0
    this.consecutiveUnrepliedProactive = 0
    this.consecutiveProactiveSilents = 0
    this.idSwitchedAtMs = 0
    this.recentProactiveNotes = []
    this.recentAssistantMessages = []
  }

  get recentTurns() {
    return this.allTurns
  }

  set recentTurns(val) {
    this.allTurns = Array.isArray(val) ? val : []
  }

  resetDialogueHistory() {
    this.allTurns = []
    this.recentAssistantMessages = []
  }

  resetAll() {
    this.current = null
    this.previousEpisodes = []
    this._resetEpisodeState()
    this.lastProactiveAtMs = 0
    this.lastProactiveSilentAtMs = 0
    this.lastUserTurnAtMs = 0
    this.recentAssistantMessages = []
  }

  endShare() {
    if (this.current) {
      this._archiveCurrent()
    }
    this.current = null
    this._resetEpisodeState()
  }

  _resetEpisodeState(floorFrameMs = 0, floorAudioMs = 0) {
    this.context.clear()
    this.facts.clear()
    this.allTurns = []
    this.openingArchive = []
    this.speechArchive = []
    this.sceneBeats = []
    this.committedFrameMs = floorFrameMs
    this.proactiveCheckedFrameMs = floorFrameMs
    this.unseenSceneCut = false
    this.unseenVisualMotion = false
    this.latestMotion = null
    this.committedAudioMs = floorAudioMs
    this.proactiveCheckedAudioMs = floorAudioMs
    this.audioActiveSinceMs = 0
    this.unseenTranscriptCount = 0
    this.inAnswerTurn = false
    this.lastProactiveSilentAtMs = 0
    this.proactiveSpokenCount = 0
    this.consecutiveUnrepliedProactive = 0
    this.consecutiveProactiveSilents = 0
    this.recentProactiveNotes = []
  }

  _isActivelyPlaying(nowMs = Date.now()) {
    const status = this.current?.playbackStatus
    if (status !== 'paused' && status !== 'stopped') return true
    const liveAudio = this.lastAudioSignalMs > 0 && nowMs - this.lastAudioSignalMs < 5_000
    const liveMotion =
      (this.latestMotion?.kind === 'motion' || this.latestMotion?.kind === 'cut') &&
      this.latestFrameMs > 0 &&
      nowMs - this.latestFrameMs < 4_500
    return liveAudio || liveMotion
  }

  _syncMediaContextBucket() {
    if (!this.current?.title) {
      this.context.delete('media:now-playing')
      return
    }
    const meta = [
      `영상: ${this.current.title}`,
      this.current.artist ? `채널: ${this.current.artist}` : '',
    ].filter(Boolean).join(' · ')
    this.context.ingest({
      source: 'media:now-playing',
      text: meta,
      strategy: 'replace-self',
    })
  }

  syncMedia(snap, nowMs = Date.now()) {
    if (!snap) return { switched: false, episode: this.current }
    const nextTitle = cleanTitle(snap.title || '')
    const nextVideoId = String(snap.videoId || '').trim()
    const nextDurationMs = Number(snap.durationMs || 0)
    const nextIsShorts = Boolean(snap.isShorts || (nextDurationMs > 0 && nextDurationMs <= 75_000))

    if (!this.current) {
      this._startEpisode({
        title: nextTitle || '공유 화면',
        artist: String(snap.artist || '').trim(),
        videoId: nextVideoId,
        isShorts: nextIsShorts,
        durationMs: nextDurationMs,
        positionMs: Number(snap.positionMs || 0),
        playbackStatus: String(snap.playbackStatus || 'unknown'),
        startedAtMs: nowMs,
      }, this.latestFrameMs, this.lastAudioSignalMs)
      this.idSwitchedAtMs = nextVideoId ? nowMs : 0
      return { switched: true, episode: this.current }
    }

    const idChanged = Boolean(nextVideoId && this.current.videoId && nextVideoId !== this.current.videoId)
    // Zero-dwell SPA guard: when videoId switched <2.5s ago and browser/SMTC title finishes catching up
    // for the SAME videoId, update title in-place instead of resetting the episode twice!
    const sameIdRecentGrace = Boolean(
      nextVideoId &&
      nextVideoId === this.current.videoId &&
      this.idSwitchedAtMs > 0 &&
      nowMs - this.idSwitchedAtMs <= 2_500
    )
    const titleChanged =
      !sameIdRecentGrace &&
      Boolean(nextTitle && nextTitle !== '공유 화면') &&
      Boolean(this.current.title && this.current.title !== '공유 화면') &&
      bigramDice(nextTitle, this.current.title) < 0.45

    if (idChanged || titleChanged) {
      this._archiveCurrent()
      this._startEpisode({
        title: nextTitle || '공유 화면',
        artist: String(snap.artist || '').trim(),
        videoId: nextVideoId,
        isShorts: nextIsShorts,
        durationMs: nextDurationMs,
        positionMs: Number(snap.positionMs || 0),
        playbackStatus: String(snap.playbackStatus || 'unknown'),
        startedAtMs: nowMs,
      }, this.latestFrameMs, this.lastAudioSignalMs)
      this.idSwitchedAtMs = idChanged ? nowMs : 0
      return { switched: true, episode: this.current }
    }

    if (nextVideoId && !this.current.videoId) {
      this.current.videoId = nextVideoId
      this.idSwitchedAtMs = nowMs
    }
    if (nextTitle && (this.current.title === '공유 화면' || sameIdRecentGrace)) {
      this.current.title = nextTitle
    }
    if (snap.isShorts) this.current.isShorts = true
    if (snap.artist && !this.current.artist) this.current.artist = String(snap.artist).trim()
    if (Number.isFinite(snap.positionMs) && snap.positionMs > 0) this.current.positionMs = snap.positionMs
    if (Number.isFinite(snap.durationMs) && snap.durationMs > 0) {
      this.current.durationMs = snap.durationMs
      if (snap.durationMs <= 75_000) this.current.isShorts = true
    }
    if (snap.playbackStatus && snap.playbackStatus !== 'unknown') {
      this.current.playbackStatus = snap.playbackStatus
    }
    this._syncMediaContextBucket()
    return { switched: false, episode: this.current }
  }

  _startEpisode(meta, floorFrameMs = 0, floorAudioMs = 0) {
    this.episodeSeq += 1
    this.current = {
      episodeId: `ep-${this.episodeSeq}`,
      ...meta,
    }
    this._resetEpisodeState(floorFrameMs, floorAudioMs)
    this._syncMediaContextBucket()
  }

  _archiveCurrent() {
    const ep = this.current
    if (!ep) return
    const first = this.openingArchive[0]?.text || this.speechArchive[0]?.text || ''
    const last = this.speechArchive.at(-1)?.text || ''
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

  /**
   * Ingests clean CPU Whisper speech recognition lines (+ DSP prosody tags).
   * Powers BOTH live 15-75s storyline comprehension (`audio:recent-speech`) AND long-term recall!
   */
  ingestSpeechLines(lines = [], nowMs = Date.now()) {
    if (!this.current) return 0
    let added = 0
    for (const line of lines || []) {
      const text = String(line?.text || '').replace(/\s+/gu, ' ').trim()
      if (!isCleanArchiveLine(text)) continue
      const atMs = Number.isFinite(line?.end) && line.end > 0 ? line.end : nowMs
      // Reject delayed Whisper batches that finished before the current episode started (prevents Video A bleed!)
      if (Number.isFinite(line?.end) && line.end > 0 && this.current.startedAtMs > 0 && atMs < this.current.startedAtMs) {
        continue
      }
      const tail = this.speechArchive.slice(-6)
      if (tail.some(item => bigramDice(item.text, text) >= 0.76)) continue
      const prosody = Array.isArray(line?.prosody)
        ? line.prosody.map(p => String(p).trim()).filter(Boolean).slice(0, 2)
        : []
      const clipped = text.slice(0, 180)
      this.speechArchive.push({ atMs, text: clipped, prosody })
      if (this.openingArchive.length < 2) {
        this.openingArchive.push({ atMs, text: clipped.slice(0, 130) })
      }
      if (this.speechArchive.length > 140) {
        this.speechArchive.shift()
      }
      this.unseenTranscriptCount += 1
      this.consecutiveProactiveSilents = 0
      added += 1
    }
    return added
  }

  // Backwards-compatible alias
  ingestWhisperArchive(lines = [], nowMs = Date.now()) {
    return this.ingestSpeechLines(lines, nowMs)
  }

  /**
   * Stores concise grounded multimodal scene notes (`메모:`) extracted in the same single GPU pass
   * so both English-dialogue and Korean-dialogue storylines stay intact across turns at zero extra GPU cost.
   */
  ingestSceneNote(note, nowMs = Date.now()) {
    if (!this.current) return false
    const clean = String(note || '')
      .replace(/\[Notice\].*/gu, '')
      .replace(/\[SILENT\]/giu, '')
      .replace(/\s+/gu, ' ')
      .trim()
      .slice(0, 96)
    if (clean.length < 6 || !isSafeMemoryText(clean)) return false
    if (/^(별다른 새 대사|뚜렷한 대사|대사 없음|정적 화면)/u.test(clean)) return false
    const recent = this.sceneBeats.slice(-4)
    if (recent.some(item => bigramDice(item.text, clean) >= 0.65)) return false
    this.sceneBeats.push({ atMs: nowMs, text: clean })
    if (this.sceneBeats.length > 8) {
      this.sceneBeats.shift()
    }
    return true
  }

  ingestAudioStatus(status, nowMs = Date.now()) {
    if (!status || !this.current) return
    this.audioKind = String(status.kind || 'silent')
    this.audioVoicedNow = Boolean(status.voicedNow)
    const sigMs = Number(status.lastSignalMs || 0)
    if (sigMs > this.lastAudioSignalMs) {
      this.lastAudioSignalMs = sigMs
      if (!this.audioActiveSinceMs) this.audioActiveSinceMs = nowMs
    }
    if (!this.audioVoicedNow && this.audioKind === 'silent') {
      this.audioActiveSinceMs = 0
    }
  }

  ingestVisualTick(tick) {
    if (!tick || !this.current) {
      return { sceneCut: false, visualMotion: false }
    }
    if (Number.isFinite(tick.capturedAt) && tick.capturedAt > 0) {
      this.latestFrameMs = tick.capturedAt
    }
    if (tick.motion && typeof tick.motion === 'object') {
      this.latestMotion = tick.motion
    }
    if (tick.sceneCut) {
      this.unseenSceneCut = true
      this.consecutiveProactiveSilents = 0
    } else if (tick.visualMotion) {
      this.unseenVisualMotion = true
    }
    return {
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
   * Formats clean Whisper storyline STRICTLY from the 15s..90s-ago window (`speechLiveDelayMs = 15s`)
   * so live 0-15s hearing belongs 100% to native Gemma 4 E4B `input_audio` WAV with ZERO typo overlap!
   */
  _formatRecentSpeechContext(nowMs = Date.now()) {
    if (!this.speechArchive.length) return ''
    const floorMs = nowMs - this.liveSpeechWindowMs
    const ceilingMs = nowMs - this.speechLiveDelayMs
    const recent = this.speechArchive
      .filter(item => item.atMs >= floorMs && item.atMs <= ceilingMs)
      .slice(-this.liveSpeechMaxLines)
    if (!recent.length) return ''
    const joined = recent
      .map(item => (item.prosody?.length ? `${item.text}(${item.prosody[0]})` : item.text))
      .join(' / ')
    return `- audio:recent-speech: ${joined}`
  }

  /**
   * Retrieves older (>18s ago) Whisper speech lines on explicit past-recall or keyword match.
   */
  _lookupPastArchive(question, nowMs = Date.now()) {
    const cutoffMs = nowMs - this.archiveMinAgeMs
    const olderSpeech = this.speechArchive.filter(item => item.atMs <= cutoffMs)
    if (!olderSpeech.length) return []

    const asksPast = PAST_RECALL_RE.test(question)
    const keywords = extractKeywords(question)
    const matchedSpeech = keywords.length
      ? olderSpeech.filter(item => {
          const low = item.text.toLowerCase()
          return keywords.some(kw => low.includes(kw))
        })
      : []

    if (!asksPast && matchedSpeech.length === 0) {
      return []
    }

    const lines = []
    const oldOpening = this.openingArchive.filter(r => r.atMs <= cutoffMs)
    if (oldOpening.length && (asksPast || /(초반|처음|맨\s*처음|시작)/iu.test(question))) {
      lines.push(`- memory:opening-speech: ${oldOpening.map(r => r.text).join(' / ')}`)
    }
    if (matchedSpeech.length) {
      lines.push(`- memory:earlier-speech: ${matchedSpeech.slice(-5).map(r => r.text).join(' / ')}`)
    } else if (asksPast) {
      lines.push(`- memory:earlier-speech: ${olderSpeech.slice(-5).map(r => r.text).join(' / ')}`)
    }
    return lines
  }

  /**
   * Builds OpenJarvis `SystemPromptBuilder` dynamic suffix:
   * - `## Session Context`: stable `media:now-playing` + anchored `audio:opening-speech` (KV-cache friendly!)
   * - `## Session Memory`: OpenJarvis `FactStore` trusted user corrections & durable episode facts
   * - `## Previous State`: OpenJarvis `TieredSummaries` L2 (50-char) + L1 (200-char) compacted earlier turns
   */
  _buildDynamicSystemSuffix(previousStateMarkdown, nowMs = Date.now()) {
    const sections = []
    const ceilingMs = nowMs - this.speechLiveDelayMs
    const matureOpening = this.openingArchive.filter(r => r.atMs <= ceilingMs)
    if (matureOpening.length) {
      this.context.ingest({
        source: 'audio:opening-speech',
        text: matureOpening.map(r => r.text).join(' / '),
        strategy: 'replace-self',
      })
    }
    const stableContext = this.context.formatContextPromptText(['media:now-playing', 'audio:opening-speech'])
    if (stableContext) {
      sections.push(`## Session Context\n\n${stableContext}`)
    }
    const memoryMd = this.facts.formatMarkdown()
    if (memoryMd) {
      sections.push(memoryMd)
    }
    if (this.sceneBeats.length) {
      const beats = this.sceneBeats.slice(-6).map(item => `- ${item.text}`).join('\n')
      sections.push(`## Earlier Beats\n\n${beats}`)
    }
    if (this.recentProactiveNotes.length) {
      const notes = this.recentProactiveNotes.slice(-3).map(t => `- ${t}`).join('\n')
      sections.push(`## Recent Self Remarks (반복 금지)\n\n${notes}`)
    }
    if (previousStateMarkdown) {
      sections.push(previousStateMarkdown)
    }
    return sections.join('\n\n')
  }

  decideUserMediaAttachment(question) {
    if (!this.current) {
      return { attachFrame: false, attachPair: false, hdDetail: false, attachAudio: false }
    }
    const q = String(question || '').trim()
    const isDetailQ = VISUAL_DETAIL_RE.test(q)
    const isRebuttal = REBUTTAL_OR_FOLLOWUP_RE.test(q)

    if (isDetailQ) {
      return { attachFrame: true, attachPair: true, hdDetail: true, attachAudio: true }
    }
    if (isRebuttal && this.allTurns.length > 0) {
      return { attachFrame: false, attachPair: false, hdDetail: false, attachAudio: false }
    }
    return { attachFrame: true, attachPair: true, hdDetail: false, attachAudio: true }
  }

  _assembleTieredPayload(finalUserContent, nowMs = Date.now()) {
    const tiered = buildTieredHistory(this.allTurns, {
      l0Turns: this.l0Turns,
      l0BatchStride: this.l0BatchStride,
      l1Turns: this.l1Turns,
    })
    const l0 = tiered.l0

    const userIndices = []
    for (let i = 0; i < l0.length; i += 1) {
      if (l0[i].role === 'user') userIndices.push(i)
    }
    const keepMediaSet = new Set(userIndices.slice(-this.kvMediaTurns))

    const messages = []
    for (let i = 0; i < l0.length; i += 1) {
      const t = l0[i]
      const msg = { role: t.role, content: t.content }
      if (t.role === 'user' && t.mediaId && keepMediaSet.has(i)) {
        msg.mediaId = t.mediaId
      }
      messages.push(msg)
    }
    if (messages.length && messages.at(-1).role === 'user') {
      messages.pop()
    }
    messages.push({ role: 'user', content: finalUserContent })

    return {
      messages,
      dynamicSystemSuffix: this._buildDynamicSystemSuffix(tiered.previousStateMarkdown, nowMs),
      tiered,
    }
  }

  prepareUserTurn(question, nowMs = Date.now()) {
    const cleanQ = String(question || '').trim()
    // OpenJarvis FactStore: automatically pin explicit user corrections / named facts as `trusted`!
    if (this.current && USER_FACT_OR_CORRECTION_RE.test(cleanQ) && cleanQ.length >= 6) {
      this.facts.add(cleanQ, { source: 'user', trust: 'trusted' })
    }

    const media = this.decideUserMediaAttachment(cleanQ)
    const asksPriorVideo = /(이전\s*영상|전\s*영상|아까\s*보던\s*영상)/iu.test(cleanQ)
    // Keep live 0-15s turn 100% pure native `input_audio` + images (NEVER dump stale Whisper right next to live media!);
    // Whisper archive powers explicit past-recall / keyword memory lookups (`memory:opening-speech`, `memory:earlier-speech`).
    const pastArchive = this._lookupPastArchive(cleanQ, nowMs)

    const contextLines = []
    if (asksPriorVideo && this.previousEpisodes.length) {
      for (const ep of this.previousEpisodes.slice(-2)) {
        contextLines.push(`- memory:previous-video: ${ep.title} (${ep.digest})`)
      }
    }
    for (const line of pastArchive) {
      contextLines.push(line)
    }

    const turnBlocks = []
    if (contextLines.length) {
      turnBlocks.push(['[Context]', ...contextLines].join('\n'))
    }
    turnBlocks.push(`사용자: ${cleanQ}`)

    const { messages, dynamicSystemSuffix, tiered } = this._assembleTieredPayload(turnBlocks.join('\n\n'), nowMs)
    this.lastUserTurnAtMs = nowMs

    return {
      messages,
      dynamicSystemSuffix,
      cleanUserUtterance: cleanQ,
      attachFrame: media.attachFrame,
      attachPair: media.attachPair,
      hdDetail: media.hdDetail,
      attachAudio: media.attachAudio,
      sinceFrameMs: this.committedFrameMs,
      sinceAudioMs: this.committedAudioMs,
      usedSpeechContext: false,
      usedArchive: pastArchive.length > 0,
      compactedCount: tiered.l1Lines.length + tiered.l2Lines.length,
      nowMs,
    }
  }

  commitTurn(
    cleanUserUtterance,
    assistantReply,
    {
      isProactive = false,
      newestFrameMs = 0,
      newestAudioMs = 0,
      mediaId = null,
      nowMs = Date.now(),
    } = {},
  ) {
    const cleanReply = String(assistantReply || '').trim()
    if (!cleanReply) return

    if (isProactive) {
      this.proactiveSpokenCount += 1
      this.consecutiveUnrepliedProactive += 1
      if (!this.allTurns.length || this.allTurns.at(-1).role === 'assistant') {
        this.allTurns.push({
          role: 'user',
          content: '(함께 시청 중)',
          mediaId: mediaId || null,
          syntheticProactive: true,
        })
      }
      this.allTurns.push({
        role: 'assistant',
        content: cleanReply,
        syntheticProactive: true,
      })
      // Prevent 5-shot speak-only monologue contamination in L0: cap un-replied proactive pairs to 1-2
      // and compact older self-remarks into a concise anti-repeat note!
      while (this.consecutiveUnrepliedProactive > this.maxUnrepliedProactiveInL0) {
        const idx = this.allTurns.findIndex(
          (t, i) =>
            t.role === 'user' &&
            t.syntheticProactive &&
            this.allTurns[i + 1]?.role === 'assistant' &&
            this.allTurns[i + 1]?.syntheticProactive
        )
        if (idx === -1) break
        const [, asst] = this.allTurns.splice(idx, 2)
        if (asst?.content) {
          this.recentProactiveNotes.push(clipText(asst.content, 60))
          if (this.recentProactiveNotes.length > 4) this.recentProactiveNotes.shift()
        }
        this.consecutiveUnrepliedProactive -= 1
      }
      this.lastProactiveAtMs = nowMs
    } else {
      this.consecutiveUnrepliedProactive = 0
      const userLine = String(cleanUserUtterance || '').trim()
      if (userLine) {
        if (this.allTurns.length && this.allTurns.at(-1).role === 'user') {
          this.allTurns.pop()
        }
        this.allTurns.push({ role: 'user', content: userLine, mediaId: mediaId || null })
      }
      this.allTurns.push({ role: 'assistant', content: cleanReply })
      this.lastUserTurnAtMs = nowMs
    }

    // Batch-aligned eviction (l0BatchStride) keeps L0 prefix KV-stable even past 20+ exchanges!
    const evictStride = Math.max(2, this.l0BatchStride - (this.l0BatchStride % 2))
    while (this.allTurns.length > this.maxTotalTurns) {
      this.allTurns.splice(0, evictStride)
    }
    this.recentAssistantMessages.push(cleanReply)
    if (this.recentAssistantMessages.length > 6) {
      this.recentAssistantMessages.shift()
    }
    const frameMark = newestFrameMs > 0 ? newestFrameMs : this.latestFrameMs
    if (frameMark > this.committedFrameMs) {
      this.committedFrameMs = frameMark
      this.proactiveCheckedFrameMs = Math.max(this.proactiveCheckedFrameMs, frameMark)
    }
    const audioMark = newestAudioMs > 0 ? newestAudioMs : this.lastAudioSignalMs
    if (audioMark > this.committedAudioMs) {
      this.committedAudioMs = audioMark
      this.proactiveCheckedAudioMs = Math.max(this.proactiveCheckedAudioMs, audioMark)
    }
    this.unseenSceneCut = false
    this.unseenVisualMotion = false
    this.unseenTranscriptCount = 0
    this.consecutiveProactiveSilents = 0
  }

  markProactiveSilent({ newestFrameMs = 0, newestAudioMs = 0, nowMs = Date.now() } = {}) {
    this.lastProactiveSilentAtMs = nowMs
    this.consecutiveProactiveSilents += 1
    const frameMark = newestFrameMs > 0 ? newestFrameMs : this.latestFrameMs
    if (frameMark > this.proactiveCheckedFrameMs) {
      this.proactiveCheckedFrameMs = frameMark
    }
    const audioMark = newestAudioMs > 0 ? newestAudioMs : this.lastAudioSignalMs
    if (audioMark > this.proactiveCheckedAudioMs) {
      this.proactiveCheckedAudioMs = audioMark
    }
    this.unseenSceneCut = false
    this.unseenVisualMotion = false
    this.unseenTranscriptCount = 0
  }

  _isShortsEpisode() {
    if (!this.current) return false
    const dur = Number(this.current.durationMs || 0)
    return Boolean(this.current.isShorts || (dur > 0 && dur <= 75_000))
  }

  _activeCooldownMs() {
    return this._isShortsEpisode() ? this.shortProactiveCooldownMs : this.normalProactiveCooldownMs
  }

  evaluateProactiveTrigger(nowMs = Date.now()) {
    if (!this.current) return { allow: false, reason: 'no_episode' }
    if (this.inAnswerTurn) return { allow: false, reason: 'in_answer_turn' }
    if (!this._isActivelyPlaying(nowMs)) {
      return { allow: false, reason: 'playback_paused' }
    }
    if (this._isShortsEpisode() && this.proactiveSpokenCount >= this.shortsMaxProactiveRemarks) {
      return { allow: false, reason: 'shorts_cap' }
    }
    if (nowMs - (this.current.startedAtMs || 0) < this.minEpisodeWarmupMs) {
      return { allow: false, reason: 'episode_warmup' }
    }
    if (this.lastProactiveAtMs > 0 && nowMs - this.lastProactiveAtMs < this._activeCooldownMs()) {
      return { allow: false, reason: 'cooldown' }
    }
    const retryWaitMs = this.consecutiveProactiveSilents >= 3
      ? this.silentRetryCooldownMs * 2
      : this.silentRetryCooldownMs
    if (this.lastProactiveSilentAtMs > 0 && nowMs - this.lastProactiveSilentAtMs < retryWaitMs) {
      return { allow: false, reason: 'silent_retry_cooldown' }
    }

    const hasFreshSpeech = this.unseenTranscriptCount > 0
    const hasFreshAudio =
      this.lastAudioSignalMs > 0 &&
      this.lastAudioSignalMs > this.proactiveCheckedAudioMs + 3_500
    const hasFreshVisual =
      (this.unseenSceneCut || this.unseenVisualMotion) &&
      (this.latestFrameMs === 0 || this.latestFrameMs > this.proactiveCheckedFrameMs + 3_500)

    if (!hasFreshSpeech && !hasFreshAudio && !hasFreshVisual) {
      return { allow: false, reason: 'idle_scene' }
    }
    if (
      !hasFreshSpeech &&
      !hasFreshVisual &&
      hasFreshAudio &&
      this.audioVoicedNow &&
      this.audioActiveSinceMs > 0 &&
      nowMs - this.audioActiveSinceMs < 3_500
    ) {
      return { allow: false, reason: 'mid_speech_wait' }
    }
    const reason = hasFreshSpeech
      ? 'speech_transcript_beat'
      : (hasFreshAudio ? 'native_audio_beat' : 'visual_beat')
    return { allow: true, reason }
  }

  prepareProactiveTurn(nowMs = Date.now()) {
    if (!this.current) return null
    // Single-line / immediate `[SILENT]` proactive turn (allows subtitle/visual reaction even when quiet, no hardcoded 반말!)
    const notice =
      '[Notice] 방금 들린 대사·하단 자막·뚜렷한 행동 변화가 보이면(소리가 작거나 없어도 자막·액션이 뚜렷하면) 한 줄(15~45자)로 친구처럼 반응해. 고정 제목 배너만 보이거나 막연한 표정 추측·직전 말 반복뿐일 때만 첫 토큰부터 [SILENT].'

    const { messages, dynamicSystemSuffix } = this._assembleTieredPayload(notice, nowMs)
    return {
      messages,
      dynamicSystemSuffix,
      attachFrame: true,
      attachAudio: true,
      sinceFrameMs: this.committedFrameMs,
      sinceAudioMs: this.proactiveCheckedAudioMs,
      usedSpeechContext: false,
      nowMs,
    }
  }

  isDuplicateDraft(draft) {
    const clean = String(draft || '').trim()
    if (!clean) return true
    if (this.recentAssistantMessages.slice(-4).some(prev => bigramDice(clean, prev) >= 0.40)) {
      return true
    }
    const fillerWords = new Set(['진짜', '완전', '너무', '정말', '그냥', '약간', '갑자기', '역시'])
    const matchesStem = (a, b) =>
      a === b || (a.length >= 2 && b.startsWith(a)) || (b.length >= 2 && a.startsWith(b))
    const draftKws = extractKeywords(clean).filter(w => !fillerWords.has(w))
    if (draftKws.length >= 2) {
      // Title-echo gate: reject drafts that merely parrot the fixed video/Shorts title (Korean stem-aware)
      const titleKws = extractKeywords(this.current?.title || '').filter(w => !fillerWords.has(w))
      if (titleKws.length >= 2) {
        const titleHits = draftKws.filter(dk => titleKws.some(tk => matchesStem(dk, tk))).length
        if (titleHits >= 2 && titleHits / draftKws.length >= 0.65) {
          return true
        }
      }
      // Topic-saturation gate: reject paraphrased loops sharing >=60% stems with last 2 assistant lines
      const recentKws = this.recentAssistantMessages
        .slice(-2)
        .flatMap(m => extractKeywords(m))
        .filter(w => !fillerWords.has(w))
      if (recentKws.length >= 2) {
        const repeatHits = draftKws.filter(dk => recentKws.some(rk => matchesStem(dk, rk))).length
        if (repeatHits >= 2 && repeatHits / draftKws.length >= 0.60) {
          return true
        }
      }
    }
    return false
  }
}
