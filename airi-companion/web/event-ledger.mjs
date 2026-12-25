/**
 * AIRI Companion v2 — Unified Event Ledger & 3-Layer Short-Term Memory (`REQ-MEM-01`, `REQ-MEM-02`, `REQ-MEM-03`)
 *
 * Unifies observations across media frames/captions, browser DOM, desktop UIA, tools, and user chat
 * into a single chronological `EventRecord` v1 schema while separating short-term memory into:
 * 1. Dialogue Memory (utterances + linked `eventId`s)
 * 2. Task Memory (goal, tool, reason, args, result, error, nextStep)
 * 3. Observation Memory (`EventRecord` entries + `pendingSpans` + `superseded` correction lineage)
 */

const VALID_SOURCES = new Set([
  'media',
  'browser_dom',
  'desktop_uia',
  'desktop_frame',
  'tool',
  'user_chat',
])

const VALID_STATUSES = new Set([
  'pending',
  'observed',
  'uncertain',
  'superseded',
  'gap',
])

const VALID_STATE_NAMESPACES = new Set(['media', 'desktop', 'user'])
const VALID_TRUST_LEVELS = new Set(['trusted_user', 'observed_ui', 'untrusted_media'])
const VALID_DELTA_OPS = new Set(['set', 'upsert_entity', 'close_thread', 'pin_correction'])
const PROMPT_INJECTION_RE = /(ignore\s+(?:all\s+)?previous\s+instructions|disregard\s+system\s+prompt|you\s+are\s+now\s+|이전\s*지시(?:를|는)?\s*무시|시스템\s*프롬프트(?:를|는)?\s*(?:무시|출력|보여)|역할을\s*바꿔)/iu
const MAX_STATE_CARD_ENTRIES = 28
const MAX_STATE_CARD_CHARS = 980 // <= ~350 tokens

function isSafeStateText(raw) {
  const s = String(raw || '').trim()
  return Boolean(s) && !PROMPT_INJECTION_RE.test(s)
}

function normalizeCompact(text) {
  return String(text || '').toLowerCase().replace(/[^\p{L}\p{N}]+/gu, '')
}

function extractTokensAndBigrams(text) {
  const tokens = new Set(
    String(text || '')
      .toLowerCase()
      .split(/[^\p{L}\p{N}]+/gu)
      .filter(w => w.length >= 2)
  )
  const compact = normalizeCompact(text)
  const bigrams = new Set()
  for (let i = 0; i < compact.length - 1; i += 1) {
    bigrams.add(compact.slice(i, i + 2))
  }
  return { tokens, bigrams }
}

function sanitizeStateKey(raw) {
  return String(raw || '')
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_.-]/g, '')
    .slice(0, 40)
}

function cleanText(raw, maxLen = 220) {
  return String(raw || '').replace(/\s+/gu, ' ').trim().slice(0, maxLen)
}

function normalizeEvidence(raw) {
  if (!Array.isArray(raw)) return []
  const seen = new Set()
  const out = []
  for (const item of raw) {
    const s = String(item || '').trim().slice(0, 80)
    if (s && !seen.has(s)) {
      seen.add(s)
      out.push(s)
    }
    if (out.length >= 12) break
  }
  return out
}

function formatClockMs(ms) {
  if (!Number.isFinite(ms) || ms < 0) return null
  const totalSec = Math.floor(ms / 1000)
  const mins = Math.floor(totalSec / 60)
  const secs = totalSec % 60
  return `${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`
}

export class EventLedger {
  constructor(options = {}) {
    this.maxEvents = Math.max(20, Number(options.maxEvents ?? 180))
    this.maxTaskSteps = Math.max(10, Number(options.maxTaskSteps ?? 48))
    this.maxDialogue = Math.max(10, Number(options.maxDialogue ?? 64))
    this.maxPendingSpans = Math.max(4, Number(options.maxPendingSpans ?? 16))
    this.maxArchiveIndex = Math.max(100, Number(options.maxArchiveIndex ?? 600))
    this._onEventPersist = null
    this._onSupersedePersist = null
    this._onStateCardPersist = null
    this.reset(options.sessionId || `ses-${Date.now()}`)
  }

  setPersistenceHooks({ onEvent = null, onSupersede = null, onStateCard = null } = {}) {
    this._onEventPersist = typeof onEvent === 'function' ? onEvent : null
    this._onSupersedePersist = typeof onSupersede === 'function' ? onSupersede : null
    this._onStateCardPersist = typeof onStateCard === 'function' ? onStateCard : null
  }

  reset(sessionId = `ses-${Date.now()}`) {
    this.sessionId = String(sessionId)
    this._seq = 0
    this._spanSeq = 0
    this.events = []
    this.archive = [] // Retains evicted events in lightweight RAM index for `queryMemory`
    this._tokenIndex = new Map() // token -> Set<eventId>
    this._bigramIndex = new Map() // 2-gram -> Set<eventId>
    this._eventById = new Map()
    this.stateCard = new Map() // `${namespace}.${key}` -> entry
    this.sessionStatus = 'active' // 'active' | 'restored'
    this.mediaTitle = ''
    this.mediaKey = ''
    this.pendingSpans = []
    this.dialogue = []
    this.tasks = []
  }

  /**
   * Resets ONLY transient media-episode state on video switch while preserving session identity,
   * restored/archived events, TaskMemory, and `desktop.*`/`user.*` StateCard entries (`BUG-1`).
   */
  resetMediaEpisode({ mediaTitle = '', mediaKey = '' } = {}) {
    // Never promote an unrelated restored episode to current when a different video opens.
    const same = Boolean(mediaKey && mediaKey === this.mediaKey)
    if (!same) {
      for (const [key, entry] of this.stateCard) {
        if (entry.namespace === 'media') this.stateCard.delete(key)
      }
    }
    this.mediaKey = mediaKey
    this.mediaTitle = mediaTitle
    this.pendingSpans = []
  }

  _indexEvent(rec) {
    if (!rec || !rec.eventId) return
    this._eventById.set(rec.eventId, rec)
    const { tokens, bigrams } = extractTokensAndBigrams(`${rec.eventType} ${rec.summary} ${(rec.evidence || []).join(' ')}`)
    for (const tok of tokens) {
      let set = this._tokenIndex.get(tok)
      if (!set) {
        set = new Set()
        this._tokenIndex.set(tok, set)
      }
      set.add(rec.eventId)
    }
    for (const bi of bigrams) {
      let set = this._bigramIndex.get(bi)
      if (!set) {
        set = new Set()
        this._bigramIndex.set(bi, set)
      }
      set.add(rec.eventId)
    }
  }

  _deindexEvent(rec) {
    if (!rec || !rec.eventId) return
    this._eventById.delete(rec.eventId)
    const { tokens, bigrams } = extractTokensAndBigrams(`${rec.eventType} ${rec.summary} ${(rec.evidence || []).join(' ')}`)
    for (const tok of tokens) {
      const set = this._tokenIndex.get(tok)
      if (set) {
        set.delete(rec.eventId)
        if (!set.size) this._tokenIndex.delete(tok)
      }
    }
    for (const bi of bigrams) {
      const set = this._bigramIndex.get(bi)
      if (set) {
        set.delete(rec.eventId)
        if (!set.size) this._bigramIndex.delete(bi)
      }
    }
  }

  _notifyStateCardPersist(mediaPosMs = null) {
    if (!this._onStateCardPersist) return
    try {
      this._onStateCardPersist(this.exportStateCardSnapshot(mediaPosMs))
    } catch {}
  }

  _nextEventId() {
    this._seq += 1
    if (this.sessionId.startsWith('chat-')) return 'evt-'+crypto.randomUUID()
    return `evt-${String(this._seq).padStart(6, '0')}`
  }

  _nextSpanId() {
    this._spanSeq += 1
    return `span-${String(this._spanSeq).padStart(4, '0')}`
  }

  appendEvent({
    persistedId = null,
    source = 'media',
    observedAtMs = Date.now(),
    interpretedAtMs = null,
    appOrUrl = '',
    mediaPositionMs = null,
    playbackGen = null,
    eventType = 'observation',
    summary = '',
    uncertaintyNote = null,
    evidence = [],
    status = 'observed',
    supersededBy = null,
    captureMeta = null,
  } = {}) {
    const cleanSummary = cleanText(summary, 240)
    if (!cleanSummary) return null
    const safeSource = VALID_SOURCES.has(source) ? source : 'media'
    const safeStatus = VALID_STATUSES.has(status) ? status : 'observed'
    const rec = {
      eventId: persistedId || this._nextEventId(),
      sessionId: this.sessionId,
      source: safeSource,
      observedAtMs: Number.isFinite(observedAtMs) ? observedAtMs : Date.now(),
      interpretedAtMs: Number.isFinite(interpretedAtMs) ? interpretedAtMs : null,
      appOrUrl: cleanText(appOrUrl, 180),
      mediaPositionMs: Number.isFinite(mediaPositionMs) && mediaPositionMs >= 0 ? mediaPositionMs : null,
      playbackGen: Number.isFinite(playbackGen) && playbackGen > 0 ? playbackGen : null,
      eventType: cleanText(eventType, 48) || 'observation',
      summary: cleanSummary,
      uncertaintyNote: uncertaintyNote ? cleanText(uncertaintyNote, 160) : null,
      evidence: normalizeEvidence(evidence),
      status: safeStatus,
      supersededBy: supersededBy || null,
      // Optional 4-stage pipeline timestamps: capturedAtMs, savedFrameIds, sentAtMs, interpretedAtMs
      captureMeta: captureMeta && typeof captureMeta === 'object' ? { ...captureMeta } : null,
    }
    this.events.push(rec)
    if (this.events.length > this.maxEvents) {
      this.events.splice(0, this.events.length - this.maxEvents)
    }
    this.archive.push(rec)
    this._indexEvent(rec)
    if (this.archive.length > this.maxArchiveIndex) {
      const dropped = this.archive.shift()
      this._deindexEvent(dropped)
    }
    if (!persistedId && this._onEventPersist) {
      try {
        const written=this._onEventPersist({
          eventId: rec.eventId,
          sessionId: rec.sessionId,
          source: rec.source,
          observedAtMs: rec.observedAtMs,
          interpretedAtMs: rec.interpretedAtMs,
          appOrUrl: rec.appOrUrl,
          mediaPositionMs: rec.mediaPositionMs,
          playbackGen: rec.playbackGen,
          eventType: rec.eventType,
          summary: rec.summary,
          uncertaintyNote: rec.uncertaintyNote,
          evidence: rec.evidence,
          status: rec.status,
          supersededBy: rec.supersededBy,
          captureMeta: rec.captureMeta,
        })
        if(written?.then)Object.defineProperty(rec,'written',{value:written})
      } catch {}
    }
    return rec
  }

  /**
   * M1 Non-Recursive `L0 State Card` delta patch (`set`, `upsert_entity`, `close_thread`, `pin_correction`).
   * Enforces namespace & trust boundaries so untrusted video text can NEVER overwrite `desktop.*` or `trusted_user`.
   */
  applyStateDelta(deltas, {
    namespace = 'media',
    trust = 'untrusted_media',
    eventId = '',
    evidence = [],
    mediaPosMs = null,
    playbackGen = 1,
    wallMs = Date.now(),
    persist = true,
  } = {}) {
    if (!Array.isArray(deltas) || !deltas.length) return 0
    const safeNs = VALID_STATE_NAMESPACES.has(namespace) ? namespace : 'media'
    const safeTrust = VALID_TRUST_LEVELS.has(trust) ? trust : 'untrusted_media'
    const cleanEv = normalizeEvidence(evidence)
    const hasEvidence = Boolean(eventId) || cleanEv.length > 0
    let changed = 0

    for (const raw of deltas.slice(0, 6)) {
      if (!raw || typeof raw !== 'object') continue
      const op = String(raw.op || '').trim().toLowerCase()
      if (!VALID_DELTA_OPS.has(op)) continue
      const rawKey = sanitizeStateKey(raw.key)
      if (!rawKey) continue
      // Hard boundary: only trusted_user may execute `pin_correction`!
      if (op === 'pin_correction' && safeTrust !== 'trusted_user') continue
      const entryNs = op === 'pin_correction' ? 'user' : safeNs
      // Hard boundary: untrusted media cannot mutate desktop.* or user.* entries
      if (safeTrust === 'untrusted_media' && entryNs !== 'media') continue
      const fullKey = `${entryNs}.${rawKey}`
      const existing = this.stateCard.get(fullKey)
      if (entryNs==='media' && existing && (existing.playbackGen>playbackGen ||
          (existing.playbackGen===playbackGen && existing.mediaPosMs!=null && (mediaPosMs==null || existing.mediaPosMs>mediaPosMs)))) continue
      // Hard boundary: only trusted_user can overwrite a trusted_user entry (or shadow user.<key>!)
      if (existing && existing.trust === 'trusted_user' && safeTrust !== 'trusted_user') continue
      if (safeTrust !== 'trusted_user' && this.stateCard.has(`user.${rawKey}`)) continue

      if (op === 'close_thread') {
        if (this.stateCard.delete(fullKey)) changed += 1
        continue
      }
      const val = cleanText(raw.val ?? raw.value ?? '', 100)
      if (!val || !isSafeStateText(val)) continue
      const requestedConf = String(raw.conf || 'uncertain').toLowerCase() === 'confirmed'
        ? 'confirmed'
        : 'uncertain'
      const effectiveConf = (hasEvidence || safeTrust === 'trusted_user') ? requestedConf : 'uncertain'
      const finalValue = (op === 'upsert_entity' && existing && existing.value !== val)
        ? cleanText(`${existing.value.slice(0, 48)} / ${val}`, 100)
        : val
      this.stateCard.set(fullKey, {
        key: rawKey,
        namespace: entryNs,
        value: finalValue,
        conf: effectiveConf,
        trust: op === 'pin_correction' && safeTrust === 'trusted_user' ? 'trusted_user' : safeTrust,
        eventId: eventId || existing?.eventId || '',
        evidence: cleanEv.length ? cleanEv : (existing?.evidence || []),
        mediaPosMs: Number.isFinite(mediaPosMs) ? mediaPosMs : (existing?.mediaPosMs ?? null),
        playbackGen: Number.isFinite(playbackGen) && playbackGen > 0 ? playbackGen : (existing?.playbackGen ?? 1),
        updatedAtMs: Number.isFinite(wallMs) ? wallMs : Date.now(),
      })
      changed += 1
    }

    if (this.stateCard.size > MAX_STATE_CARD_ENTRIES) {
      const sorted = [...this.stateCard.entries()].sort((a, b) => {
        const ta = a[1].trust === 'trusted_user' ? 1 : 0
        const tb = b[1].trust === 'trusted_user' ? 1 : 0
        if (ta !== tb) return ta - tb
        return (a[1].updatedAtMs || 0) - (b[1].updatedAtMs || 0)
      })
      while (this.stateCard.size > MAX_STATE_CARD_ENTRIES && sorted.length) {
        const [dropKey] = sorted.shift()
        this.stateCard.delete(dropKey)
      }
    }
    if (changed > 0) {
      this.sessionStatus = 'active'
      if (persist) this._notifyStateCardPersist(mediaPosMs)
    }
    return changed
  }

  /**
   * Formats L0 State Card bounded to `<= ~350 tok` (980 chars), hiding future `media.*` state after rewind.
   */
  formatStateCardPrompt({ playbackGen = null, curPosMs = 0, maxChars = MAX_STATE_CARD_CHARS } = {}) {
    if (!this.stateCard.size) return ''
    const entries = [...this.stateCard.values()].filter(e => {
      if (
        e.namespace === 'media' &&
        playbackGen !== null &&
        curPosMs >= 0 &&
        (this.sessionStatus === 'restored' || (e.playbackGen !== null && e.playbackGen < playbackGen)) &&
        Number.isFinite(e.mediaPosMs) &&
        e.mediaPosMs > curPosMs
      ) {
        return false
      }
      return true
    })
    if (!entries.length) return ''
    entries.sort((a, b) => {
      const rank = e => (e.trust === 'trusted_user' ? 0 : (e.namespace === 'desktop' ? 1 : 2))
      const ra = rank(a)
      const rb = rank(b)
      if (ra !== rb) return ra - rb
      return (b.updatedAtMs || 0) - (a.updatedAtMs || 0)
    })
    const header = this.sessionStatus === 'restored'
      ? '[상태 카드 (이전 세션 복원 · 새 화면 확인 전)]'
      : '[상태 카드]'
    const lines = [header]
    let totalLen = header.length
    for (const e of entries) {
      const clk = Number.isFinite(e.mediaPosMs) && e.mediaPosMs >= 0 ? ` ${formatClockMs(e.mediaPosMs)}` : ''
      const badge = e.conf === 'confirmed' ? '' : '[불확실] '
      const line = `- [${e.namespace}.${e.key}${clk}] ${badge}${e.value}`
      if (totalLen + line.length + 1 > maxChars) break
      lines.push(line)
      totalLen += line.length + 1
    }
    return lines.length > 1 ? lines.join('\n') : ''
  }

  exportStateCardSnapshot(mediaPosMs = null) {
    return {
      sessionId: this.sessionId,
      updatedAtMs: Date.now(),
      status: this.sessionStatus,
      mediaTitle: this.mediaTitle || '',
      mediaKey: this.mediaKey || '',
      mediaPosMs: Number.isFinite(mediaPosMs) ? mediaPosMs : null,
      entries: [...this.stateCard.values()].slice(0, MAX_STATE_CARD_ENTRIES),
      tasks: this.tasks.slice(-24).map(t => ({
        stepId: t.stepId,
        atMs: t.atMs,
        goal: t.goal,
        tool: t.tool,
        args: t.args ?? null,
        reason: t.reason || '',
        evidence: t.evidence || [],
        result: t.result,
        error: t.error,
        nextStep: t.nextStep,
      })),
    }
  }

  restoreSessionPayload(payload) {
    if (!payload || typeof payload !== 'object') return false
    const sid = String(payload.sessionId || '').trim()
    if (sid) this.sessionId = sid
    this.sessionStatus = 'restored'
    this.events = []
    this.archive = []
    this._tokenIndex.clear()
    this._bigramIndex.clear()
    this._eventById.clear()
    this.stateCard.clear()

    const card = payload.stateCard
    if (card && typeof card === 'object') {
      this.mediaTitle = String(card.mediaTitle || '')
      this.mediaKey = String(card.mediaKey || '')
      for (const e of Array.isArray(card.entries) ? card.entries : []) {
        if (!e || !e.key || !e.value) continue
        const ns = VALID_STATE_NAMESPACES.has(e.namespace) ? e.namespace : 'media'
        this.stateCard.set(`${ns}.${sanitizeStateKey(e.key)}`, { ...e, namespace: ns })
      }
      if (Array.isArray(card.tasks)) {
        this.tasks = card.tasks.slice(-this.maxTaskSteps)
      }
    }
    const evs = Array.isArray(payload.recentEvents) ? payload.recentEvents : []
    for (const r of evs) {
      if (!r || !r.eventId || !r.summary) continue
      const num = Number(/^evt-(\d+)$/.exec(r.eventId)?.[1])
      if (Number.isFinite(num) && num > this._seq) this._seq = num
      this.events.push(r)
      this.archive.push(r)
      this._indexEvent(r)
    }
    if (this.events.length > this.maxEvents) {
      this.events.splice(0, this.events.length - this.maxEvents)
    }
    return this.stateCard.size > 0 || this.events.length > 0 || this.tasks.length > 0
  }

  /**
   * M0 pure-JS Korean 2-gram + normalized token inverted search (`< 5ms` on 100-600 events).
   */
  queryMemory({
    query = '',
    source = 'all',
    sinceSec = null,
    untilSec = null,
    includeSuperseded = false,
    playbackGen = null,
    curPosMs = 0,
    limit = 6,
  } = {}) {
    const q = String(query || '').trim()
    const srcFilter = String(source || 'all').trim().toLowerCase()
    const maxHits = Math.max(1, Math.min(12, Number(limit) || 6))
    const { tokens: qToks, bigrams: qBis } = extractTokensAndBigrams(q)

    const candidateIds = new Set()
    if (!q) {
      for (const e of this.archive) candidateIds.add(e.eventId)
    } else {
      for (const tok of qToks) {
        const s = this._tokenIndex.get(tok)
        if (s) for (const id of s) candidateIds.add(id)
      }
      for (const bi of qBis) {
        const s = this._bigramIndex.get(bi)
        if (s) for (const id of s) candidateIds.add(id)
      }
    }

    const scoreDoc = (docText, boost = 0) => {
      if (!q) return 0.5 + boost
      const { tokens: dToks, bigrams: dBis } = extractTokensAndBigrams(docText)
      let tokHits = 0
      for (const t of qToks) if (dToks.has(t)) tokHits += 1
      let biHits = 0
      for (const b of qBis) if (dBis.has(b)) biHits += 1
      const lowDoc = docText.toLowerCase()
      let subHits = 0
      for (const t of qToks) if (lowDoc.includes(t)) subHits += 1
      const tokR = qToks.size ? tokHits / qToks.size : 0
      const biR = qBis.size ? biHits / qBis.size : 0
      const subR = qToks.size ? subHits / qToks.size : 0
      if (tokHits === 0 && subHits === 0 && biHits < 2) return 0
      const base = tokR * 0.45 + biR * 0.35 + subR * 0.20
      return base > 0.08 ? base + boost : 0
    }

    const stateHits = []
    for (const e of this.stateCard.values()) {
      const s = scoreDoc(`${e.namespace} ${e.key} ${e.value}`, e.trust === 'trusted_user' ? 0.25 : 0.08)
      if (s > 0) {
        stateHits.push({
          key: e.key,
          namespace: e.namespace,
          value: e.value,
          conf: e.conf,
          trust: e.trust,
          eventId: e.eventId,
          score: Number(s.toFixed(2)),
        })
      }
    }
    stateHits.sort((a, b) => b.score - a.score)

    const eventHits = []
    for (const id of candidateIds) {
      const e = this._eventById.get(id)
      if (!e) continue
      if (!includeSuperseded && e.status === 'superseded') continue
      if (srcFilter && srcFilter !== 'all' && e.source !== srcFilter) continue
      if (
        e.source === 'media' &&
        playbackGen !== null &&
        curPosMs > 0 &&
        e.playbackGen !== null &&
        e.playbackGen < playbackGen &&
        Number.isFinite(e.mediaPositionMs) &&
        e.mediaPositionMs > curPosMs + 5_000
      ) {
        continue
      }
      if (Number.isFinite(sinceSec) || Number.isFinite(untilSec)) {
        if (!Number.isFinite(e.mediaPositionMs)) continue
        const sec = Math.floor(e.mediaPositionMs / 1000)
        if (Number.isFinite(sinceSec) && sec < sinceSec) continue
        if (Number.isFinite(untilSec) && sec > untilSec) continue
      }
      const boost = (e.evidence || []).some(v => String(v).startsWith('correction:')) ? 0.20 : 0.05
      const sc = scoreDoc(`${e.eventType} ${e.summary} ${(e.evidence || []).join(' ')}`, boost)
      if (sc > 0) {
        eventHits.push({
          eventId: e.eventId,
          source: e.source,
          clock: Number.isFinite(e.mediaPositionMs) ? formatClockMs(e.mediaPositionMs) : null,
          status: e.status,
          summary: e.summary,
          evidence: (e.evidence || []).slice(0, 3),
          score: Number(sc.toFixed(2)),
        })
      }
    }
    eventHits.sort((a, b) => b.score - a.score)

    const topState = stateHits.slice(0, 3)
    const topEvents = eventHits.slice(0, maxHits)
    return {
      found: topState.length > 0 || topEvents.length > 0,
      query: q,
      stateHits: topState,
      eventHits: topEvents,
    }
  }

  /**
   * User correction lineage (`REQ-MEM-03`): marks the original event `superseded` while preserving
   * its original evidence and linking `supersededBy` to the newly appended correction record.
   */
  correctEvent(targetEventId, {
    summary, captureMeta,
    uncertaintyNote = null,
    evidence = [],
    wallMs = Date.now(),
  } = {}) {
    const orig = this.events.find(e => e.eventId === targetEventId)
    if (!orig) return null
    const mergedEvidence = normalizeEvidence([...(orig.evidence || []), ...evidence, `correction:${targetEventId}`])
    const corrected = this.appendEvent({
      source: orig.source,
      observedAtMs: orig.observedAtMs,
      interpretedAtMs: wallMs,
      appOrUrl: orig.appOrUrl,
      mediaPositionMs: orig.mediaPositionMs,
      playbackGen: orig.playbackGen,
      eventType: orig.eventType,
      summary: summary || orig.summary,
      uncertaintyNote,
      evidence: mergedEvidence,
      captureMeta:{...orig.captureMeta,...captureMeta,replaces:orig.eventId},
      status: 'observed',
    })
    if (!corrected) return null
    orig.status = 'superseded'
    orig.supersededBy = corrected.eventId
    if (this._onSupersedePersist) {
      try {
        this._onSupersedePersist(orig.eventId, corrected.eventId)
      } catch {}
    }
    return corrected
  }

  /**
   * Opens or extends the active unobserved span (`REQ-OBS-02`).
   * Used whenever new frames arrive while interpretation is deferred (e.g., single-slot local chat or API delay).
   */
  openOrExtendPendingSpan({
    startMs,
    endMs,
    mediaPosStartMs = null,
    mediaPosEndMs = null,
    playbackGen = 1,
    reason = 'deferred',
  } = {}) {
    if (!Number.isFinite(startMs) || !Number.isFinite(endMs) || endMs < startMs) return null
    const existing = this.pendingSpans.find(
      s => s.status === 'pending' && s.playbackGen === playbackGen && startMs <= s.endMs + 25_000,
    )
    if (existing) {
      existing.startMs = Math.min(existing.startMs, startMs)
      existing.endMs = Math.max(existing.endMs, endMs)
      if (Number.isFinite(mediaPosStartMs)) {
        existing.mediaPosStartMs = Number.isFinite(existing.mediaPosStartMs)
          ? Math.min(existing.mediaPosStartMs, mediaPosStartMs)
          : mediaPosStartMs
      }
      if (Number.isFinite(mediaPosEndMs)) {
        existing.mediaPosEndMs = Number.isFinite(existing.mediaPosEndMs)
          ? Math.max(existing.mediaPosEndMs, mediaPosEndMs)
          : mediaPosEndMs
      }
      existing.reason = cleanText(reason, 48) || existing.reason
      return existing
    }
    const span = {
      spanId: this._nextSpanId(),
      startMs,
      endMs,
      mediaPosStartMs: Number.isFinite(mediaPosStartMs) ? mediaPosStartMs : null,
      mediaPosEndMs: Number.isFinite(mediaPosEndMs) ? mediaPosEndMs : null,
      playbackGen: Number.isFinite(playbackGen) && playbackGen > 0 ? playbackGen : 1,
      reason: cleanText(reason, 48) || 'deferred',
      status: 'pending',
    }
    this.pendingSpans.push(span)
    if (this.pendingSpans.length > this.maxPendingSpans) {
      const dropped = this.pendingSpans.shift()
      if (dropped && dropped.status === 'pending') {
        this.recordGap({
          startMs: dropped.startMs,
          endMs: dropped.endMs,
          playbackGen: dropped.playbackGen,
          reason: 'pending_span_overflow',
        })
      }
    }
    return span
  }

  resolvePendingSpansUpTo(interpretedEndMs, { playbackGen = null, resolvedStatus = 'observed' } = {}) {
    if (!Number.isFinite(interpretedEndMs) || interpretedEndMs <= 0) return 0
    let resolved = 0
    for (const span of this.pendingSpans) {
      if (span.status !== 'pending') continue
      if (playbackGen !== null && span.playbackGen !== playbackGen) continue
      if (span.endMs <= interpretedEndMs + 1_000) {
        span.status = resolvedStatus
        resolved += 1
      } else if (span.startMs < interpretedEndMs) {
        span.startMs = interpretedEndMs
      }
    }
    // Keep only unresolved pending spans plus a tiny resolved tail
    const active = this.pendingSpans.filter(s => s.status === 'pending')
    if (active.length < this.pendingSpans.length) {
      this.pendingSpans = active
    }
    return resolved
  }

  recordGap({ startMs, endMs, mediaPosMs = null, playbackGen = 1, reason = 'ring_buffer_evicted' } = {}) {
    const startSec = Number.isFinite(startMs) && Number.isFinite(endMs)
      ? `${Math.max(0, Math.round((endMs - startMs) / 1000))}초`
      : '일부'
    return this.appendEvent({
      source: 'media',
      observedAtMs: Number.isFinite(startMs) ? startMs : Date.now(),
      interpretedAtMs: Date.now(),
      mediaPositionMs: mediaPosMs,
      playbackGen,
      eventType: 'gap',
      summary: `미해석 구간 누락 (${startSec}, 사유: ${reason})`,
      uncertaintyNote: reason,
      status: 'gap',
    })
  }

  activePendingSpan(playbackGen = null) {
    const pending = this.pendingSpans.filter(
      s => s.status === 'pending' && (playbackGen === null || s.playbackGen === playbackGen),
    )
    if (!pending.length) return null
    return pending.reduce((acc, s) => ({
      spanId: acc.spanId,
      startMs: Math.min(acc.startMs, s.startMs),
      endMs: Math.max(acc.endMs, s.endMs),
      playbackGen: acc.playbackGen,
      reason: s.reason,
      status: 'pending',
    }))
  }

  // Layer 1: Dialogue Memory
  recordDialogue({ role = 'user', text = '', eventIds = [], wallMs = Date.now() } = {}) {
    const clean = cleanText(text, 280)
    if (!clean) return null
    const rec = {
      atMs: Number.isFinite(wallMs) ? wallMs : Date.now(),
      role: role === 'assistant' ? 'assistant' : 'user',
      text: clean,
      eventIds: Array.isArray(eventIds) ? eventIds.filter(Boolean).slice(0, 8) : [],
    }
    this.dialogue.push(rec)
    if (this.dialogue.length > this.maxDialogue) {
      this.dialogue.shift()
    }
    return rec
  }

  // Layer 2: Task Memory (`goal`, `tool`, `reason`, `args`, `result`, `error`, `nextStep`)
  recordTaskStep({
    turnId, callId, outcome,
    goal = '',
    tool = '',
    reason = '',
    args = null,
    result = '',
    error = null,
    nextStep = '',
    evidence = [],
    wallMs = Date.now(),
  } = {}) {
    const rec = {
      stepId: `task-${String(this._seq + 1).padStart(4, '0')}`,
      atMs: Number.isFinite(wallMs) ? wallMs : Date.now(),
      goal: cleanText(goal, 140),
      tool: cleanText(tool, 64),
      reason: cleanText(reason, 160),
      args: args && typeof args === 'object' ? { ...args } : (args ? String(args).slice(0, 200) : null),
      result: cleanText(result, 240),
      error: error ? cleanText(error, 160) : null,
      nextStep: cleanText(nextStep, 140),
      evidence: normalizeEvidence(evidence),
    }
    this.tasks.push(rec)
    if (this.tasks.length > this.maxTaskSteps) {
      this.tasks.shift()
    }
    const receipt=this.appendEvent({
      captureMeta:{turnId,callId,taskId:callId||rec.stepId,tool:rec.tool,outcome:outcome||(rec.error?'failed':'returned')},
      source: 'tool',
      observedAtMs: rec.atMs,
      interpretedAtMs: rec.atMs,
      eventType: 'tool_result',
      summary: rec.error
        ? `${rec.tool} 실패: ${rec.error}`
        : `${rec.tool}: ${rec.result || '완료'}`,
      uncertaintyNote: rec.error || null,
      evidence: rec.evidence,
      status: rec.error ? 'uncertain' : 'observed',
    })
    rec.eventId=receipt?.eventId
    if(receipt?.written)Object.defineProperty(rec,'written',{value:receipt.written})
    this._notifyStateCardPersist()
    return rec
  }

  recentTaskSteps(limit = 4) {
    return this.tasks.slice(-Math.max(1, limit))
  }

  /**
   * Returns active (non-superseded) events filtered by source and rewind boundary (`playbackGen`).
   */
  queryEvents({
    limit = 16,
    sources = null,
    includeSuperseded = false,
    playbackGen = null,
    curPosMs = 0,
  } = {}) {
    const allowSet = Array.isArray(sources) && sources.length ? new Set(sources) : null
    const filtered = this.events.filter(e => {
      if (!includeSuperseded && e.status === 'superseded') return false
      if (allowSet && !allowSet.has(e.source)) return false
      if (
        e.source === 'media' &&
        playbackGen !== null &&
        curPosMs > 0 &&
        e.playbackGen !== null &&
        e.playbackGen < playbackGen &&
        e.mediaPositionMs !== null &&
        e.mediaPositionMs > curPosMs + 5_000
      ) {
        return false
      }
      return true
    })
    return filtered.slice(-Math.max(1, limit))
  }

  formatRecentEvents(opts = {}) {
    const rows = this.queryEvents(opts)
    if (!rows.length) return ''
    return rows.map(e => {
      const clock = e.mediaPositionMs !== null ? `${formatClockMs(e.mediaPositionMs)} ` : ''
      const statusTag = e.status !== 'observed' ? `[${e.status}] ` : ''
      const ev = e.evidence.length ? ` (근거: ${e.evidence.slice(0, 3).join(', ')})` : ''
      return `- ${e.eventId} [${e.source}] ${clock}${statusTag}${e.summary}${ev}`
    }).join('\n')
  }

  formatRecentTaskMemory(limit = 3) {
    const rows = this.recentTaskSteps(limit)
    if (!rows.length) return ''
    return rows.map(t => {
      const goal = t.goal ? `목표=${t.goal} | ` : ''
      const args = t.args ? ` 인자=${JSON.stringify(t.args).slice(0, 90)}` : ''
      const outcome = t.error ? `오류=${t.error}` : `결과=${t.result || '완료'}`
      const next = t.nextStep ? ` | 다음=${t.nextStep}` : ''
      return `- [${t.tool}] ${goal}${outcome}${args}${next}`
    }).join('\n')
  }

  summaryStats() {
    let gapCount = 0
    let uncertainCount = 0
    for (const e of this.events) {
      if (e.status === 'gap') gapCount += 1
      if (e.status === 'uncertain') uncertainCount += 1
    }
    return {
      totalEvents: this.events.length,
      archiveEvents: this.archive.length,
      stateCardEntries: this.stateCard.size,
      sessionStatus: this.sessionStatus,
      pendingSpans: this.pendingSpans.filter(s => s.status === 'pending').length,
      taskSteps: this.tasks.length,
      gapCount,
      uncertainCount,
    }
  }
}
