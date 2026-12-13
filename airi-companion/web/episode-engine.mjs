/**
 * AIRI Companion v2 — Native Multimodal Episode Engine (Path A + Whisper Long-Term Archive).
 *
 * Design principles (Decision #1 locked):
 * 1. Live 0-12s Hearing & Vision = 100% Native Gemma 4 E4B (`input_audio` WAV + 2x 768px Bilinear frames,
 *    auto-upgraded to 1280px HD on small-text/chart questions). ZERO WinRT OCR, ZERO YouTube timedtext scraping!
 * 2. Relaxed 5-8s CPU Whisper Archive = strictly isolated to `speechArchive` (NEVER injected into normal
 *    real-time or proactive turns!). Only retrieved when the user asks about earlier (>18s ago) content.
 * 3. Multi-Turn KV Media Cache: keeps `mediaId` references on the last 2 user turns so Rust re-hydrates
 *    identical multimodal embeddings for 100% KV-cache hits (`cache_n`) without IPC base64 bloat.
 * 4. Pure Human Dialogue History (`recentTurns`): never polluted with telemetry walls or fake turns.
 */

const BROWSER_SUFFIX_RE = /\s*(?:[-–—|·]\s*(?:YouTube|Google Chrome|Microsoft\u200b?\s*Edge|Chrome|Edge|Whale|Naver Whale|Brave|Firefox|Opera|VLC media player|PotPlayer|팟플레이어))+\s*$/iu
const LEADING_BADGE_RE = /^\(\d+\)\s*/u

const VISUAL_DETAIL_RE = /(글자|닉네임|제목|숫자|수치|퍼센트|%|표\b|그래프|차트|코드|읽어|적혀|써져|작은|자막\s*뭐)/iu
const REBUTTAL_OR_FOLLOWUP_RE = /(아니라|아니잖아|맞잖아|그게\s*아니고|내\s*말은|말이잖아|틀렸|그\s*뜻이|왜\s*그렇게|방금\s*네가|아까\s*말한)/iu
const PAST_RECALL_RE = /(아까|초반|처음|맨\s*처음|전에|방금\s*전|앞에서|이전|그때|전체|지금까지|요약|몇\s*페이지|몇\s*분)/iu
const BROKEN_JAMO_RE = /[ㄱ-ㅎㅏ-ㅣ]{2,}|[\u3131-\u3163][가-힣][\u3131-\u3163]/u
const HANJA_NOISE_RE = /[\u4E00-\u9FFF]/u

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
      // Rare double-final codas ㄽ(13), ㄾ(14), ㄿ(15) almost exclusively indicate corrupted recognition outside 곬/핥/읊
      if ((coda === 13 || coda === 14 || coda === 15) && !'곬핥읊'.includes(ch)) {
        return true
      }
    }
  }
  return false
}

export function isCleanArchiveLine(text) {
  const s = String(text || '').replace(/\s+/gu, ' ').trim()
  if (!s) return false
  const compact = normalizeCompact(s)
  if (compact.length < 4) return false
  // Block stray jamo, corrupted Hangul codas, and stray CJK Hanja tokens (e.g. "습부는 그驪로 끝낫고")
  if (BROKEN_JAMO_RE.test(s) || HANJA_NOISE_RE.test(s) || hasGarbledHangulSyllable(s)) {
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

export function formatLabel() {
  return '네이티브 A/V'
}

export class EpisodeEngine {
  constructor(options = {}) {
    this.maxRecentTurns = Number(options.maxRecentTurns ?? 10) // 5 pure user+assistant pairs
    this.kvMediaTurns = Number(options.kvMediaTurns ?? 2) // Keep A/V mediaId on last 2 user turns for KV cache hits
    this.minEpisodeWarmupMs = Number(options.minEpisodeWarmupMs ?? 10_000) // Watch ~10s before first proactive check
    this.shortProactiveCooldownMs = Number(options.shortProactiveCooldownMs ?? 12_000)
    this.normalProactiveCooldownMs = Number(options.normalProactiveCooldownMs ?? 20_000)
    this.archiveMinAgeMs = Number(options.archiveMinAgeMs ?? 18_000) // Strictly >18s old so live 0-12s stays pure native audio
    this.maxPreviousEpisodes = Number(options.maxPreviousEpisodes ?? 6)

    this.episodeSeq = 0
    this.current = null
    this.previousEpisodes = []

    // Pure human dialogue ONLY (+ optional Rust mediaId for last 2 turns)
    this.recentTurns = [] // [{ role: 'user'|'assistant', content: string, mediaId?: string|null }]

    // Strictly Isolated Long-Term Whisper Archive (5-8s sentence chunks; NEVER injected into live turns!)
    this.openingArchive = [] // first 3 clean archived sentences
    this.speechArchive = [] // [{ atMs, text }] up to 120 lines (~20-30 min)

    // Real-time 0ms A/V watermarks
    this.latestFrameMs = 0
    this.committedFrameMs = 0
    this.proactiveCheckedFrameMs = 0
    this.unseenSceneCut = false
    this.unseenVisualMotion = false

    this.lastAudioSignalMs = 0
    this.committedAudioMs = 0
    this.proactiveCheckedAudioMs = 0
    this.audioVoicedNow = false
    this.audioKind = 'silent'
    this.audioActiveSinceMs = 0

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

  _resetEpisodeState(floorFrameMs = 0, floorAudioMs = 0) {
    this.recentTurns = []
    this.openingArchive = []
    this.speechArchive = []
    this.committedFrameMs = floorFrameMs
    this.proactiveCheckedFrameMs = floorFrameMs
    this.unseenSceneCut = false
    this.unseenVisualMotion = false
    this.committedAudioMs = floorAudioMs
    this.proactiveCheckedAudioMs = floorAudioMs
    this.audioActiveSinceMs = 0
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
        startedAtMs: nowMs,
      }, this.latestFrameMs, this.lastAudioSignalMs)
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
        startedAtMs: nowMs,
      }, this.latestFrameMs, this.lastAudioSignalMs)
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
    return { switched: false, episode: this.current }
  }

  _startEpisode(meta, floorFrameMs = 0, floorAudioMs = 0) {
    this.episodeSeq += 1
    this.current = {
      episodeId: `ep-${this.episodeSeq}`,
      ...meta,
    }
    this._resetEpisodeState(floorFrameMs, floorAudioMs)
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
   * Stores relaxed 5-8s Whisper lines STRICTLY in the long-term auxiliary archive.
   * NEVER used in live current turns or proactive turns!
   */
  ingestWhisperArchive(lines = [], nowMs = Date.now()) {
    if (!this.current) return 0
    let added = 0
    for (const line of lines || []) {
      const text = String(line?.text || '').replace(/\s+/gu, ' ').trim()
      if (!isCleanArchiveLine(text)) continue
      const tail = this.speechArchive.slice(-6)
      if (tail.some(item => bigramDice(item.text, text) >= 0.76)) continue
      const atMs = Number.isFinite(line?.end) && line.end > 0 ? line.end : nowMs
      const clipped = text.slice(0, 180)
      this.speechArchive.push({ atMs, text: clipped })
      if (this.openingArchive.length < 3) {
        this.openingArchive.push({ atMs, text: clipped.slice(0, 130) })
      }
      if (this.speechArchive.length > 120) {
        this.speechArchive.shift()
      }
      added += 1
    }
    return added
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
    if (tick.sceneCut) {
      this.unseenSceneCut = true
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
   * Retrieves ONLY older (>18s ago) Whisper archive snippets on explicit past-recall or keyword match.
   * Returns empty string on normal live turns so Gemma 4 E4B relies 100% on native `input_audio` + vision!
   */
  _lookupPastArchive(question, nowMs = Date.now()) {
    if (!this.speechArchive.length) return ''
    const cutoffMs = nowMs - this.archiveMinAgeMs
    const older = this.speechArchive.filter(item => item.atMs <= cutoffMs)
    if (!older.length) return ''

    const asksPast = PAST_RECALL_RE.test(question)
    const keywords = extractKeywords(question)
    const matched = keywords.length
      ? older.filter(item => {
          const low = item.text.toLowerCase()
          return keywords.some(kw => low.includes(kw))
        })
      : []

    if (!asksPast && matched.length === 0) {
      return ''
    }

    const lines = []
    const oldOpening = this.openingArchive.filter(r => r.atMs <= cutoffMs)
    if (oldOpening.length && (asksPast || /(초반|처음|맨\s*처음|시작)/iu.test(question))) {
      lines.push(`영상 초반 기록: ${oldOpening.map(r => r.text).join(' / ')}`)
    }
    if (matched.length) {
      lines.push(`관련 과거 대사: ${matched.slice(-5).map(r => r.text).join(' / ')}`)
    } else if (asksPast) {
      lines.push(`이전 구간 흐름: ${older.slice(-6).map(r => r.text).join(' / ')}`)
    }
    return lines.join('\n')
  }

  /**
   * Always-Eyes+Ears Open (Decision #1):
   * - Attaches 2x 768px keyframes + live 10-12s WAV (`input_audio`) on ALL normal video chat turns!
   * - Upgrades newest frame to 1280px HD on explicit small-text/chart/nickname queries.
   * - Skips distracting fresh A/V ONLY on direct verbal corrections/rebuttals (`~가 아니라 ~잖아`)
   *   so AIRI responds cleanly to the user's verbal correction in `recentTurns`.
   */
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
    if (isRebuttal && this.recentTurns.length > 0) {
      return { attachFrame: false, attachPair: false, hdDetail: false, attachAudio: false }
    }
    return { attachFrame: true, attachPair: true, hdDetail: false, attachAudio: true }
  }

  _assembleMessages(finalUserContent) {
    // Only keep `mediaId` on the last `kvMediaTurns` user turns so Rust re-hydrates A/V for KV hits!
    const userIndices = []
    for (let i = 0; i < this.recentTurns.length; i += 1) {
      if (this.recentTurns[i].role === 'user') userIndices.push(i)
    }
    const keepMediaSet = new Set(userIndices.slice(-this.kvMediaTurns))

    const out = []
    for (let i = 0; i < this.recentTurns.length; i += 1) {
      const t = this.recentTurns[i]
      const msg = { role: t.role, content: t.content }
      if (t.role === 'user' && t.mediaId && keepMediaSet.has(i)) {
        msg.mediaId = t.mediaId
      }
      out.push(msg)
    }
    if (out.length && out.at(-1).role === 'user') {
      out.pop()
    }
    out.push({ role: 'user', content: finalUserContent })
    return out
  }

  prepareUserTurn(question, nowMs = Date.now()) {
    const cleanQ = String(question || '').trim()
    const media = this.decideUserMediaAttachment(cleanQ)
    const asksPriorVideo = /(이전\s*영상|전\s*영상|아까\s*보던\s*영상)/iu.test(cleanQ)
    const pastArchive = this._lookupPastArchive(cleanQ, nowMs)

    const blocks = []
    if (this.current?.title) {
      const meta = [
        `영상: ${this.current.title}`,
        this.current.artist ? `채널: ${this.current.artist}` : '',
      ].filter(Boolean).join(' · ')
      blocks.push(`[시청 중] ${meta}`)
    }
    if (asksPriorVideo && this.previousEpisodes.length) {
      blocks.push(
        '[이전 영상 참고]\n' +
        this.previousEpisodes.slice(-2).map(e => `- ${e.title}: ${e.digest}`).join('\n'),
      )
    }
    if (pastArchive) {
      blocks.push(`[이전 구간 음성 기록 참고 — 장기 기억 보조용, 현재 화면/원음이 우선]\n${pastArchive}`)
    }
    blocks.push(`사용자: ${cleanQ}`)

    return {
      messages: this._assembleMessages(blocks.join('\n\n')),
      cleanUserUtterance: cleanQ,
      attachFrame: media.attachFrame,
      attachPair: media.attachPair,
      hdDetail: media.hdDetail,
      attachAudio: media.attachAudio,
      sinceFrameMs: this.committedFrameMs,
      sinceAudioMs: this.committedAudioMs,
      usedArchive: Boolean(pastArchive),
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
      if (!this.recentTurns.length || this.recentTurns.at(-1).role === 'assistant') {
        this.recentTurns.push({ role: 'user', content: '(함께 시청 중)', mediaId: mediaId || null })
      }
      this.recentTurns.push({ role: 'assistant', content: cleanReply })
      this.lastProactiveAtMs = nowMs
    } else {
      const userLine = String(cleanUserUtterance || '').trim()
      if (userLine) {
        if (this.recentTurns.length && this.recentTurns.at(-1).role === 'user') {
          this.recentTurns.pop()
        }
        this.recentTurns.push({ role: 'user', content: userLine, mediaId: mediaId || null })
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
  }

  markProactiveSilent({ newestFrameMs = 0, newestAudioMs = 0, nowMs = Date.now() } = {}) {
    this.lastProactiveAtMs = nowMs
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
    // Wait ~10s into a new video so AIRI watches/hears a full beat before ever speaking!
    if (nowMs - (this.current.startedAtMs || 0) < this.minEpisodeWarmupMs) {
      return { allow: false, reason: 'episode_warmup' }
    }
    if (this.lastProactiveAtMs > 0 && nowMs - this.lastProactiveAtMs < this._activeCooldownMs()) {
      return { allow: false, reason: 'cooldown' }
    }

    const hasFreshAudio =
      this.lastAudioSignalMs > 0 &&
      this.lastAudioSignalMs > this.proactiveCheckedAudioMs + 4_500
    const hasFreshVisualCut =
      this.unseenSceneCut &&
      (this.latestFrameMs === 0 || this.latestFrameMs > this.proactiveCheckedFrameMs + 4_000)

    if (!hasFreshAudio && !hasFreshVisualCut) {
      return { allow: false, reason: 'idle_scene' }
    }
    // If voice is actively mid-sentence (< 11s continuous), wait briefly for natural pause so we catch the full thought
    if (hasFreshAudio && this.audioVoicedNow && this.audioActiveSinceMs > 0 && nowMs - this.audioActiveSinceMs < 11_000) {
      return { allow: false, reason: 'mid_speech_wait' }
    }
    return { allow: true, reason: hasFreshAudio ? 'native_audio_beat' : 'visual_cut' }
  }

  prepareProactiveTurn(nowMs = Date.now()) {
    if (!this.current) return null
    const promptBody = [
      this.current.title ? `[시청 중] 영상: ${this.current.title}` : '',
      '지시: 방금 보고 들은 연속 2컷 화면(작화·표정·동작)과 실제 음성을 바탕으로, 기본값은 침묵([SILENT])이다. 평범한 설명·도입부·전환·소개글이면 무조건 [SILENT]만 출력하고 즉시 끝내라. 진짜 인상적인 작화·연출이나 웃기고 황당한 순간일 때만 해설체("화면에는/설명하고 있네")와 이모지 없이 담백한 구어체 1문장(35자 내외)으로 반응해라.',
    ].filter(Boolean).join('\n\n')

    return {
      messages: this._assembleMessages(promptBody),
      attachFrame: true,
      attachAudio: true,
      sinceFrameMs: this.committedFrameMs,
      sinceAudioMs: this.proactiveCheckedAudioMs,
      nowMs,
    }
  }

  isDuplicateDraft(draft) {
    const clean = String(draft || '').trim()
    if (!clean) return true
    return this.recentAssistantMessages.slice(-4).some(prev => bigramDice(clean, prev) >= 0.40)
  }
}
