export const RECOVERY_WINDOW_MS = 24_000
const MAX_PENDING = 3

export class VisualRecovery {
  constructor(onGap) {
    this.onGap = onGap
    this.pending = new Map()
    this.completed = new Set()
    this.recent = []
    this.activeId = null
    this.lastGapAt = 0
  }

  capture(view, cut) {
    const [before, middle] = this.recent
    this.recent = [middle, view]
    if (cut) this.retain({ ...view, priority: 1 })
    if (before && middle && before.scope.source === middle.scope.source &&
        middle.scope.source === view.scope.source && view.at - middle.at <= 3200 &&
        before.frame.sampleHash === view.frame.sampleHash &&
        before.frame.sampleHash !== middle.frame.sampleHash) {
      this.retain({ ...middle, priority: 2, reference: before })
      return true
    }
    return cut
  }

  retain(view) {
    const id = view.frame.id
    if (id === this.activeId || this.completed.has(id)) return
    const previous = this.pending.get(id)
    if (!previous || view.priority > previous.priority) this.pending.set(id, view)
    if (this.pending.size > MAX_PENDING) {
      const dropped = [...this.pending.values()].sort((a, b) => a.priority - b.priority || a.at - b.at)[0]
      this.finish(dropped)
      this.gap(dropped)
    }
  }

  prune(now) {
    for (const view of this.pending.values()) {
      if (now - view.at > RECOVERY_WINDOW_MS) {
        this.finish(view)
        this.gap(view)
      }
    }
  }

  next(liveId) {
    return [...this.pending.values()].filter(view => view.frame.id !== liveId)
      .sort((a, b) => b.priority - a.priority || a.at - b.at)[0]
  }

  continuityStart(at) {
    const outstanding = [...this.pending.values()].filter(view => view.at < at).map(view => view.at)
    return Math.max(at - 12_000, Math.min(this.lastGapAt, at), ...outstanding)
  }

  begin(view) {
    const id = view.frame.id
    this.activeId = id
    const retained = this.pending.get(id)
    this.pending.delete(id)
    return retained || view
  }

  finish(view) {
    const id = view.frame.id
    if (id === this.activeId) this.activeId = null
    this.pending.delete(id)
    this.completed.add(id)
    if (this.completed.size > 128) this.completed.delete(this.completed.values().next().value)
  }

  retry(view, now) {
    this.activeId = null
    if (!view.retried && now - view.at <= RECOVERY_WINDOW_MS) {
      this.retain({ ...view, priority: Math.max(2, view.priority || 0), retried: true })
      return this.pending.has(view.frame.id)
    }
    this.finish(view)
    this.gap(view)
    return false
  }

  gap(view) {
    this.lastGapAt = Math.max(this.lastGapAt, view.at)
    this.onGap(view.at)
  }

  close() {
    for (const view of this.pending.values()) this.gap(view)
    this.pending.clear()
    this.recent = []
    this.completed.clear()
    this.activeId = null
  }
}
