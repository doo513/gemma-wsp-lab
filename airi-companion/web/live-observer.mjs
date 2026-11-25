import { liveCutPair } from './proactive-agent.mjs'

// Keep one live sample and a bounded set of changes. Raw video lives in the separate encoder ring.
export class LiveObserver {
  constructor(onGap = () => {}) {
    this.onGap = onGap
    this.reset()
  }

  reset() {
    this.generation = (this.generation || 0) + 1
    this.last = this.latest = this.motion = this.lastConfirmed = this.priorDistinct = null
    this.changes = []
    this.lastCutAt = this.lastMotionAt = this.liveTurns = 0
    this.lastTakenId = null
    this.retrySlot = null
  }

  get pending() { return this.changes.length + Number(Boolean(this.latest)) + Number(Boolean(this.motion)) + Number(Boolean(this.retrySlot)) }

  offer(frame, at) {
    if (!frame?.image) return
    const prior = this.last
    if (prior && (prior.frame.importanceScope !== frame.importanceScope || at - prior.seenAt > 1500)) this.reset()
    const last = this.last
    if (last && (last.frame.id === frame.id || last.frame.image === frame.image)) {
      last.seenAt = at
      return
    }
    const before = last && { frame: last.frame, at: last.seenAt }
    const changedAfterStill = last && last.seenAt - last.since >= 900 && frame.changedPixels >= 0.001
    const pair = before && before.at < at && frame.motion?.kind !== 'gap' &&
      (liveCutPair(last.frame, frame, this.lastCutAt) || changedAfterStill)
    if (this.priorDistinct && last && at - last.since <= 3200 && this.priorDistinct.frame.image === frame.image &&
        last.frame.id !== this.lastTakenId && !this.changes.some(candidate => candidate.frame.id === last.frame.id)) {
      this.retain({ kind: 'pair', frame: last.frame, at: last.since, scope: frame.importanceScope,
        before: this.priorDistinct, transient: true })
    }
    this.priorDistinct = before
    this.last = { frame, since: at, seenAt: at }
    const item = { kind: pair ? 'pair' : 'image', frame, at, scope: frame.importanceScope, before: pair ? before : null }
    const landing = this.changes.at(-1)
    if (!pair && landing && !landing.retried && !landing.transient && at - landing.signalAt <= 650) {
      landing.frame = frame
      landing.at = at
      return
    }
    if (pair) {
      this.lastCutAt = at
      item.signalAt = at
      this.retain(item)
      this.latest = null
    } else this.latest = item
  }

  retain(item) {
    this.changes.push(item)
    if (this.changes.length > 4) {
      const index = this.changes.findIndex(candidate => !candidate.transient && !candidate.retried)
      const [displaced] = this.changes.splice(Math.max(0, index), 1)
      this.onGap(displaced.before.at, displaced.at, 'skipped')
    }
  }

  requestMotion(item) {
    if (item.kind === 'video' || item.at - this.lastMotionAt < 4500) return
    this.lastMotionAt = item.at
    this.motion = { frame: item.frame, at: item.at, scope: item.scope }
  }

  take(now, ring) {
    const retry = this.retrySlot
    if (retry) {
      const live = [this.latest, ...this.changes].filter(candidate => candidate && candidate.at > retry.item.at)
        .sort((a,b) => b.at - a.at)[0]
      if (live && !retry.servedLive) {
        retry.servedLive = true
        if (live === this.latest) this.latest = null
        else this.changes.splice(this.changes.indexOf(live), 1)
        this.lastTakenId = live.frame.id
        return live
      }
      if (now >= retry.notBefore) {
        this.retrySlot = null
        this.lastTakenId = retry.item.frame.id
        return retry.item
      }
    }
    if (this.motion && now - this.motion.at > 6500) {
      this.onGap(this.motion.at, this.motion.at, 'skipped')
      this.motion = null
    }
    if (this.motion) {
      const batch = ring.around(this.motion.at, this.motion.scope)
      if (batch) {
        const item = { ...this.motion, kind: 'video', at: batch.end, batch }
        this.motion = null
        return item
      }
    }
    while (this.changes.length && now - this.changes[0].at > 22_000) {
      const old = this.changes.shift()
      this.onGap(old.before.at, old.at, 'skipped')
    }
    // Keep a brief scene change even when the camera immediately returns. A newer ordinary
    // sample remains available on the following turn.
    const newest = this.changes.at(-1)
    const recover = this.liveTurns >= 3 && this.changes.length > 1 && now - this.changes[0].at > 4500
    // Serve a fresh anchor before old comparisons. The displaced event stays eligible on a quiet turn.
    if (!recover && newest && this.latest && this.latest.at - newest.at >= 1600 && now - this.latest.at < 1800) {
      const fresh = this.latest
      this.latest = null
      this.lastTakenId = fresh.frame.id
      this.liveTurns++
      return fresh
    }
    const urgent = this.changes.findIndex(candidate => candidate.transient && !candidate.retried)
    const index = urgent >= 0 ? urgent : recover ? 0 : this.changes.length - 1
    const candidate = this.changes[index]
    if (candidate?.signalAt && now - candidate.signalAt < 300 && !candidate.transient && !candidate.retried) return null
    const change = index >= 0 ? this.changes.splice(index, 1)[0] : null
    if (change) {
      if (this.latest?.at <= change.at) this.latest = null
      this.lastTakenId = change.frame.id
      this.liveTurns = recover ? 0 : this.liveTurns + 1
      return change
    }
    const live = this.latest
    this.latest = null
    if (live) this.lastTakenId = live.frame.id
    return live
  }

  retry(item, now) {
    if (item.retried || item.kind === 'video') {
      this.onGap(item.before?.at ?? item.at, item.at, 'skipped')
      return
    }
    item.retried = true
    if (this.retrySlot) this.onGap(this.retrySlot.item.before?.at ?? this.retrySlot.item.at, this.retrySlot.item.at, 'skipped')
    this.retrySlot = { item, notBefore: now + 600, servedLive: false }
  }
}
