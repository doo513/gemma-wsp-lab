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
    this.reset(options.sessionId || `ses-${Date.now()}`)
  }

  reset(sessionId = `ses-${Date.now()}`) {
    this.sessionId = String(sessionId)
    this._seq = 0
    this._spanSeq = 0
    this.events = []
    this.pendingSpans = []
    this.dialogue = []
    this.tasks = []
  }

  _nextEventId() {
    this._seq += 1
    return `evt-${String(this._seq).padStart(6, '0')}`
  }

  _nextSpanId() {
    this._spanSeq += 1
    return `span-${String(this._spanSeq).padStart(4, '0')}`
  }

  appendEvent({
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
      eventId: this._nextEventId(),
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
    return rec
  }

  /**
   * User correction lineage (`REQ-MEM-03`): marks the original event `superseded` while preserving
   * its original evidence and linking `supersededBy` to the newly appended correction record.
   */
  correctEvent(targetEventId, {
    summary,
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
      status: 'observed',
    })
    if (!corrected) return null
    orig.status = 'superseded'
    orig.supersededBy = corrected.eventId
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
      stepId: `task-${String(this.tasks.length + 1).padStart(4, '0')}`,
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
    this.appendEvent({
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
      pendingSpans: this.pendingSpans.filter(s => s.status === 'pending').length,
      taskSteps: this.tasks.length,
      gapCount,
      uncertainCount,
    }
  }
}
