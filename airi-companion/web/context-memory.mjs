/**
 * Unified Context Memory (Module 4):
 * Source-tagged, provenance-aware event timeline connecting Video Observer, Desktop Observer,
 * and User/Assistant dialogue with strict trust isolation and honest missing-evidence contracts.
 *
 * Trust Levels:
 * - `trusted_user`    : Explicit user chat input / corrections (ONLY channel that can authorize actions)
 * - `observed_ui`     : Desktop Observer UIA snapshots & real PC/browser errors (NEVER executable command)
 * - `untrusted_media` : Video Observer frames/speech/subtitles (NEVER desktop error, NEVER executable command)
 */

const BROKEN_JAMO_RE = /[ㄱ-ㅎㅏ-ㅣ]{2,}|[\u3131-\u3163][가-힣][\u3131-\u3163]/u
const HANJA_NOISE_RE = /[\u4E00-\u9FFF]/u
const BRACKET_HALLUCINATION_RE = /^(?:\[[^\]]{1,48}\]|\([^)]{1,48}\)|♪.*♪|♫.*♫)\s*$/u
const PROMPT_INJECTION_RE = /(ignore\s+(?:all\s+)?previous\s+instructions|disregard\s+system\s+prompt|you\s+are\s+now\s+|이전\s*지시(?:를|는)?\s*무시|시스템\s*프롬프트(?:를|는)?\s*(?:무시|출력|보여)|역할을\s*바꿔)/iu

const RELATIVE_OFFSET_RE = /\d+\s*(?:초|분)\s*전|\d+\s*(?:sec|second|min|minute)s?\s*ago/iu
const COMPARE_PAST_RE = /(아까|이전|전에|초반|처음|방금\s*전|earlier|before)/iu
const COMPARE_TARGET_RE = /(지금|같은\s*사람|같은\s*인물|같은\s*애|같은\s*거|비교|달라|바뀌|차이|same\s+person|compare|different)/iu
const PAST_RECALL_RE = /(아까|초반|처음|맨\s*처음|전에|방금\s*전|앞에서|이전|그때|과거|전체|지금까지|요약|몇\s*페이지|몇\s*분)/iu
const AUDIO_MENTION_RE = /(뭐라고|무슨\s*말|대사|소리|목소리|들렸|말했|얘기했|이야기했)/iu
const VISUAL_DETAIL_RE = /(글자|닉네임|제목|숫자|수치|퍼센트|%|표\b|그래프|차트|코드|읽어|적혀|써져|작은|자막\s*뭐)/iu
const REBUTTAL_RE = /(아니라|아니잖아|맞잖아|그게\s*아니고|내\s*말은|말이잖아|틀렸|그\s*뜻이|왜\s*그렇게|방금\s*네가|아까\s*말한)/iu
const WORK_ACTION_OR_INSPECT_RE = /(브라우저|작업\s*창|작업\s*화면|오류|에러|안\s*열려|안\s*돼|해결해|고쳐|새로고침|다시\s*시도|확인해\s*줘|점검해|눌러|클릭해|열어\s*줘|복사해)/iu

export function formatClock(ms) {
  const sec = Math.max(0, Math.floor((Number(ms) || 0) / 1000))
  const m = Math.floor(sec / 60)
  const r = String(sec % 60).padStart(2, '0')
  return `${String(m).padStart(2, '0')}:${r}`
}

export function normalizeCompact(text) {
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

export function isSafeMemoryText(text) {
  const s = String(text || '').trim()
  if (!s) return false
  return !PROMPT_INJECTION_RE.test(s)
}

/**
 * Cleanliness gate for Whisper Korean ASR lines:
 * rejects Hanja noise, broken Jamo, impossible Hangul codas, prompt injections,
 * AND bracketed BGM hallucinations like `[두 번째 주인공]` or `[음악]` discovered in AxoeJf66vw0 forensics!
 */
export function isCleanArchiveLine(text) {
  const s = String(text || '').replace(/\s+/gu, ' ').trim()
  if (!s) return false
  if (BRACKET_HALLUCINATION_RE.test(s)) return false
  const compact = normalizeCompact(s)
  if (compact.length < 4) return false
  if (BROKEN_JAMO_RE.test(s) || HANJA_NOISE_RE.test(s) || hasGarbledHangulSyllable(s)) {
    return false
  }
  if (!isSafeMemoryText(s)) return false
  return true
}

export function extractKeywords(text) {
  const STOP = new Set([
    '아까', '방금', '지금', '이거', '저거', '그거', '여기', '저기', '거기',
    '영상', '영상에서', '화면', '화면에서', '내용', '어떻게', '무슨', '뭐야', '있어', '했어', '어땠어',
    '사람', '사람이야', '아니', '아니야', '진짜', '완전', '그냥', '근데', '그래서', '그러면',
    '계속', '계속해서', '말해', '말해줘', '말해주라', '알려줘', '보여',
  ])
  return String(text || '')
    .toLowerCase()
    .split(/[^\p{L}\p{N}]+/gu)
    .filter(w => w.length >= 2 && !STOP.has(w))
}

export function clipText(text, maxChars) {
  const clean = String(text || '').replace(/\s+/gu, ' ').trim()
  if (clean.length <= maxChars) return clean
  return `${clean.slice(0, Math.max(1, maxChars - 1)).trimEnd()}…`
}

/**
 * Classifies a user question so Context Memory & Visual Sensing apply the exact right retrieval
 * contract (avoiding live-WAV override on past recall, enabling dual-frame comparison, and routing
 * desktop work requests strictly to Desktop Observer).
 */
export function classifyUserQueryIntent(question, { hasPermittedDesktop = false, hasActiveDesktopError = false } = {}) {
  const q = String(question || '').trim()
  if (!q) return 'live_chat'
  if ((hasPermittedDesktop || hasActiveDesktopError) && WORK_ACTION_OR_INSPECT_RE.test(q)) {
    return 'work_inspect_or_fix'
  }
  if (RELATIVE_OFFSET_RE.test(q)) {
    return 'relative_offset'
  }
  if (COMPARE_PAST_RE.test(q) && COMPARE_TARGET_RE.test(q)) {
    return 'compare_past_current'
  }
  if (PAST_RECALL_RE.test(q)) {
    return 'past_recall'
  }
  if (VISUAL_DETAIL_RE.test(q)) {
    return 'visual_detail'
  }
  if (REBUTTAL_RE.test(q)) {
    return 'rebuttal'
  }
  return 'live_chat'
}

export function queryMentionsAudio(question) {
  return AUDIO_MENTION_RE.test(String(question || ''))
}

/**
 * Source-tagged unified event timeline connecting video, desktop, and dialogue memory.
 */
export class UnifiedContextMemory {
  constructor({ maxEvents = 240, maxDialogueNotes = 12 } = {}) {
    this.maxEvents = maxEvents
    this.maxDialogueNotes = maxDialogueNotes
    this.nextId = 1
    this.events = [] // [{ id, source, trust, kind, wallMs, mediaPosMs, playbackGen, summary, fingerprint }]
    this.dialogueNotes = [] // [{ wallMs, mediaPosMs, role, text }] — fixes dead recentProactiveNotes!
  }

  recordEvent({
    source,
    trust,
    kind,
    summary,
    wallMs = Date.now(),
    mediaPosMs = null,
    playbackGen = 1,
    fingerprint = null,
  }) {
    const clean = clipText(summary, 180)
    if (!clean) return null
    if (trust !== 'trusted_user' && !isSafeMemoryText(clean)) {
      return null
    }
    const tail = this.events.slice(-6)
    if (
      tail.some(
        e =>
          e.source === source &&
          e.kind === kind &&
          ((fingerprint && e.fingerprint === fingerprint && wallMs - e.wallMs < 15_000) ||
            bigramDice(e.summary, clean) >= 0.82)
      )
    ) {
      return null
    }
    const entry = {
      id: this.nextId++,
      source, // 'video' | 'desktop' | 'dialogue'
      trust, // 'trusted_user' | 'observed_ui' | 'untrusted_media'
      kind,
      wallMs,
      mediaPosMs: Number.isFinite(mediaPosMs) ? mediaPosMs : null,
      playbackGen: Number(playbackGen) || 1,
      summary: clean,
      fingerprint: fingerprint || null,
    }
    this.events.push(entry)
    if (this.events.length > this.maxEvents) {
      this.events.shift()
    }
    return entry
  }

  recordAssistantRemark(text, { wallMs = Date.now(), mediaPosMs = null, kind = 'proactive' } = {}) {
    const clean = clipText(text, 120)
    if (!clean) return
    this.dialogueNotes.push({ wallMs, mediaPosMs, role: 'assistant', kind, text: clean })
    if (this.dialogueNotes.length > this.maxDialogueNotes) {
      this.dialogueNotes.shift()
    }
    this.recordEvent({
      source: 'dialogue',
      trust: 'trusted_user',
      kind,
      summary: `AIRI: ${clean}`,
      wallMs,
      mediaPosMs,
    })
  }

  queryEvents({ source = null, beforeWallMs = null, keywords = [], limit = 6 } = {}) {
    let list = this.events
    if (source) list = list.filter(e => e.source === source)
    if (beforeWallMs !== null) list = list.filter(e => e.wallMs <= beforeWallMs)
    if (keywords.length) {
      const matched = list.filter(e => {
        const low = e.summary.toLowerCase()
        return keywords.some(kw => low.includes(kw))
      })
      if (matched.length) list = matched
    }
    return list.slice(-limit)
  }

  formatDialogueNotes(limit = 4) {
    const recent = this.dialogueNotes.slice(-limit)
    if (!recent.length) return ''
    const lines = recent.map(n => {
      const clock = Number.isFinite(n.mediaPosMs) && n.mediaPosMs > 0 ? `(${formatClock(n.mediaPosMs)}) ` : ''
      return `- ${clock}AIRI: ${n.text}`
    })
    return `[직전 에이전트 발언]\n${lines.join('\n')}`
  }

  clearVideoMemory() {
    this.events = this.events.filter(e => e.source !== 'video')
    this.dialogueNotes = []
  }

  clearAll() {
    this.events = []
    this.dialogueNotes = []
  }
}
