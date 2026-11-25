// One byte per quarter-second, 240 bytes/minute. Bits describe evidence within a bin,
// not an assertion that the model understood everything between two images.
export const SLOT_MS = 250
const MINUTE = 60_000
const CAPTURE = 1, IMAGE = 2, SAME = 4, CLIP = 8, SKIPPED = 16, UNAVAILABLE = 32

function category(bits) {
  if (!(bits & CAPTURE)) return bits & UNAVAILABLE ? 'unavailable' : 'noSample'
  if (bits & IMAGE) return 'image'
  if (bits & SAME) return 'same'
  if (bits & CLIP) return 'clip'
  if (bits & SKIPPED) return 'skipped'
  return 'unreviewed'
}

export function coverageSummary(blocks, start, until) {
  if (!blocks.length || until <= start) return null
  const byMinute = new Map(blocks.map(block => [block.minute, block]))
  const counts = { image:0, same:0, clip:0, skipped:0, unreviewed:0, unavailable:0, noSample:0 }
  const gaps = []
  for (let at = Math.floor(start / SLOT_MS) * SLOT_MS; at < until; at += SLOT_MS) {
    const minute = Math.floor(at / MINUTE) * MINUTE
    const status = category(byMinute.get(minute)?.slots[(at - minute) / SLOT_MS] || 0)
    counts[status]++
    if (['unreviewed', 'skipped', 'unavailable', 'noSample'].includes(status)) {
      const end = Math.min(until, at + SLOT_MS)
      const last = gaps.at(-1)
      if (last?.status === status && last.end === at) last.end = end
      else gaps.push({ start:Math.max(start, at), end, status })
    }
  }
  return { start, until, slotMs:SLOT_MS, counts, gapCount:gaps.length, recentGaps:gaps.slice(-4) }
}

export class ObservationCoverage {
  constructor(write, onError = () => {}) {
    this.write = write
    this.onError = onError
    this.dirty = new Set()
    this.blocks = new Map()
  }

  begin(scope) {
    if (this.scope?.id === scope.id) return
    if (this.scope && !this.scope.closed) this.end(this.scope.shareId, scope.start)
    this.scope = { ...scope, through:scope.start, closed:false }
    this.blocks = new Map()
    this.mark(scope.id, scope.start, 0)
  }

  restore(blocks) {
    if (this.scope || !blocks.length) return
    const latest = blocks.reduce((a,b) => b.start > a.start || (b.start === a.start && b.through > a.through) ? b : a)
    const rows = blocks.filter(b => b.scopeId === latest.scopeId && b.shareId === latest.shareId)
    this.blocks = new Map(rows.map(b => [b.minute, b]))
    this.scope = { id:latest.scopeId, shareId:latest.shareId, source:latest.source, start:latest.start,
      through:Math.max(...rows.map(b => b.through)), closed:true,
      lastCaptureAt:Math.max(0, ...rows.map(b => b.lastCaptureAt || 0)),
      lastObservationAt:Math.max(0, ...rows.map(b => b.lastObservationAt || 0)) }
  }

  mark(id, at, bits) {
    const scope = this.scope
    if (!scope || scope.closed || scope.id !== id || !Number.isSafeInteger(at) || at < scope.start) return
    const minute = Math.floor(at / MINUTE) * MINUTE
    let block = this.blocks.get(minute)
    if (!block) {
      block = { scopeId:id, shareId:scope.shareId, source:scope.source, start:scope.start,
        minute, through:at, closed:false, slots:new Uint8Array(MINUTE / SLOT_MS) }
      this.blocks.set(minute, block)
      for (const key of this.blocks.keys()) if (key < minute - 2 * MINUTE) this.blocks.delete(key)
    }
    const i = Math.floor((at - minute) / SLOT_MS)
    block.slots[i] |= bits
    block.through = Math.max(block.through, at)
    scope.through = Math.max(scope.through, at)
    if (at === scope.through) {
      if (scope.lastCaptureAt) block.lastCaptureAt = scope.lastCaptureAt
      if (scope.lastObservationAt) block.lastObservationAt = scope.lastObservationAt
    }
    this.dirty.add(block)
    this.schedule()
    return block
  }

  capture(id, at) {
    const block = this.mark(id, at, CAPTURE)
    if (!block) return
    block.lastCaptureAt = Math.max(at, block.lastCaptureAt || 0)
    this.scope.lastCaptureAt = Math.max(at, this.scope.lastCaptureAt || 0)
  }
  unavailable(id, at) { this.mark(id, at, UNAVAILABLE) }
  skipped(id, at) { this.mark(id, at, SKIPPED) }

  range(id, from, until, bits) {
    if (until <= from) return
    for (let at = from; at < until; at = (Math.floor(at / SLOT_MS) + 1) * SLOT_MS) this.mark(id, at, bits)
  }

  observe(id, view, hasObservation = true) {
    if (view.video) this.range(id, view.video.start, view.video.end, CLIP)
    else for (const frame of view.coverage?.frames || [{ at:view.at }]) this.mark(id, frame.at, IMAGE | CAPTURE)
    const at = view.at ?? view.video?.end
    const block = this.mark(id, at, 0)
    if (block && hasObservation) {
      block.lastObservationAt = Math.max(at, block.lastObservationAt || 0)
      this.scope.lastObservationAt = Math.max(at, this.scope.lastObservationAt || 0)
    }
  }

  identical(id, from, through) {
    this.range(id, from, through + 1, SAME)
  }

  recent(until, windowMs = 30_000) {
    if (!this.scope) return null
    const end = this.scope.closed ? Math.min(until, this.scope.through) : until
    const summary = coverageSummary([...this.blocks.values()], Math.max(this.scope.start, end - windowMs), end)
    if (!summary) return null
    summary.lastCaptureAt = this.scope.lastCaptureAt && this.scope.lastCaptureAt <= end ? this.scope.lastCaptureAt : null
    summary.lastObservationAt = this.scope.lastObservationAt && this.scope.lastObservationAt <= end ? this.scope.lastObservationAt : null
    return summary
  }

  end(shareId, at) {
    if (!this.scope || this.scope.shareId !== shareId || this.scope.closed) return
    const block = this.mark(this.scope.id, Math.max(at, this.scope.through), 0)
    block.closed = this.scope.closed = true
    return this.flush().catch(this.onError)
  }

  schedule() {
    if (!this.write || this.timer || this.saving) return
    this.timer = setTimeout(() => { this.timer = null; void this.flush().catch(this.onError) }, 3000)
  }

  flush() {
    clearTimeout(this.timer)
    this.timer = null
    if (this.saving) return this.saving
    if (!this.write || !this.dirty.size) return Promise.resolve()
    this.saving = Promise.resolve().then(async () => {
      while (this.dirty.size) {
        const batch = [...this.dirty].slice(0, 8)
        for (const block of batch) this.dirty.delete(block)
        try { await this.write(batch.map(b => ({ ...b, slots:Array.from(b.slots) }))) }
        catch (error) { for (const b of batch) this.dirty.add(b); throw error }
      }
    }).finally(() => { this.saving = null; if (this.dirty.size) this.schedule() })
    return this.saving
  }
}
