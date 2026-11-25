import {
  activeRules,
  activityGap,
  allowComment,
  applyFeedback,
  applyUserOperations,
  confirmWatch,
  emptyMemory,
  inScope,
  waitingWatches,
  WatchCandidates,
} from './personal-memory.mjs'

export class PersonalCompanion {
  constructor({ invoke, context, occupied, canVerify = () => !occupied(), beforeDeliver, present, issue }) {
    Object.assign(this, { invoke, context, occupied, canVerify, beforeDeliver, present, issue })
    this.memory = emptyMemory()
    this.shared = { rules: [], feedback: {} }
    this.activity = 'unknown'
    this.candidates = new WatchCandidates()
    this.writes = Promise.resolve()
  }

  async load(session) {
    this.resetShare()
    this.sessionId = session.meta.sessionId
    this.memory = session.personal || emptyMemory()
    this.shared = await this.invoke('other_session_preferences', { sessionId: this.sessionId })
    this.wake()
  }

  resetShare() {
    this.cancelVerification()
    this.activity = 'unknown'
    this.candidates.clear()
    this.lastCheck = new Map()
    this.lastCheckStatus = ''
    this.clearReaction()
  }

  write(owner, reduce) {
    const save = this.writes.then(async () => {
      for (let attempt = 0; attempt < 3; attempt++) {
        const memory = await this.invoke('session_personal_memory', { sessionId: owner })
        if (!reduce(memory)) return false
        try {
          const saved = await this.invoke('save_personal_memory', { sessionId: owner, memory })
          if (this.sessionId === owner) this.memory = saved
          else this.shared = await this.invoke('other_session_preferences', { sessionId: this.sessionId })
          return true
        } catch (error) {
          if (!String(error).includes('memory_revision_conflict') || attempt === 2) throw error
        }
      }
    })
    this.writes = save.catch(() => {})
    return save
  }

  get rules() {
    return activeRules(this.memory, this.shared, this.context())
  }
  get watching() {
    return waitingWatches(this.memory, this.context())
  }
  get noticeDue() {
    return this.candidates.items.some((item) => item.nominated) ||
      this.memory.watches.some((watch) => watch.status === 'confirmed')
  }
  nextWatches() {
    const watches = this.watching
    if (watches.length <= 10) return watches
    const offset = (this.watchOffset || 0) % watches.length
    this.watchOffset = offset + 10
    return Array.from({ length: 10 }, (_, i) => watches[(offset + i) % watches.length])
  }
  allowed(draft = '') {
    return allowComment(this.rules, this.activity, draft)
  }
  gap() {
    let factor = activityGap(this.memory, this.shared, this.activity)
    for (const rule of this.rules) {
      if (!['any', this.activity].includes(rule.activity)) continue
      if (rule.kind === 'less') factor = Math.max(2, factor)
      if (rule.kind === 'more') factor = Math.min(0.8, factor)
    }
    return factor
  }
  get topics() {
    return this.rules
      .filter(
        (r) =>
          r.kind === 'avoid' && (this.activity === 'unknown' || ['any', this.activity].includes(r.activity)),
      )
      .map((r) => r.subject)
  }

  async prepare(typed, messageId, context, requestId, frozenFrame) {
    this.clearReaction()
    const entries = [
      ...this.rules,
      ...this.memory.watches.filter(
        (w) => inScope(w, context) && ['waiting', 'needs_target', 'confirmed'].includes(w.status),
      ),
    ]
    const hints = entries
      .slice(-32)
      .map(({ id, kind, subject, status }) => ({ id, kind, subject: subject.slice(0, 120), status }))
    const plan = await this.invoke('interpret_user_turn', {
      id: requestId, typed, entries: hints, liveShare: Boolean(context.shareId || context.hasEventMemory),
    })
    if (context.sessionId !== this.sessionId) throw Error('대화가 변경되었습니다.')
    const revoked = new Set()
    for (const op of plan.ops || []) {
      if (
        op.kind === 'watch' &&
        op.referent === 'pointing' &&
        frozenFrame &&
        context.shareId === this.context().shareId
      ) {
        op.targetName = await this.invoke('bind_watch_target', {
          id: requestId,
          clause: op.quote,
          image: frozenFrame.image,
        })
        if (context.shareId !== this.context().shareId) op.targetName = null
      }
      const previous = entries.find((item) => item.id === op.targetId)
      if (
        op.kind === 'revoke' &&
        previous &&
        previous.owner !== this.sessionId &&
        !revoked.has(op.targetId)
      ) {
        await this.write(previous.owner, (memory) =>
          applyUserOperations(memory, [op], { ...context, messageId, typed }),
        )
        revoked.add(op.targetId)
      }
    }
    let changed = false
    if (plan.ops?.length)
      changed = await this.write(context.sessionId, (memory) =>
        applyUserOperations(memory, plan.ops, { ...context, messageId, typed }),
      )
    return { ...plan, handled: changed || revoked.size > 0 }
  }

  contextText() {
    const rules = this.rules
      .filter((r) => r.activity === 'any' || r.activity === this.activity)
      .slice(-10)
      .map((r) => [r.kind, (r.subject || r.quote).slice(0, 140)])
    const open = this.memory.watches
      .filter(
        (w) => ['waiting', 'needs_target', 'confirmed'].includes(w.status) && inScope(w, this.context()),
      )
      .slice(-6)
      .map((w) => ({
        request: w.subject,
        target: w.targetName,
        status: w.status,
        lastShareEnded: w.coverage?.endedAt,
      }))
    return rules.length || open.length
      ? '[현재 사용자가 직접 맡긴 지시와 알림] 직접 질문은 응답한다. needs_target이면 어떤 대상인지 사용자에게 확인한다. 알림 완료는 앱이 확인한 뒤 전달한다.\n' +
          JSON.stringify({ rules, open })
      : ''
  }

  closeCoverage(sessionId, shareId, source, at) {
    const watches = this.memory.watches.filter(
      (w) =>
        w.status === 'waiting' &&
        inScope(w, { sessionId, shareId, now: at }) &&
        (!w.source || w.source === source),
    )
    if (!watches.length) return
    const observed = new Map(this.lastCheck)
    const dropped = this.candidates.dropped
    void this.write(sessionId, (memory) => {
      let changed = false
      for (const watch of memory.watches) {
        if (watch.status !== 'waiting' || !watches.some((item) => item.id === watch.id)) continue
        watch.coverage = {
          shareId,
          endedAt: at,
          lastObservedAt: observed.get(watch.id)?.at || null,
          unverifiedCandidatesDropped: dropped,
        }
        if (watch.scope === 'share') watch.status = 'expired'
        changed = true
      }
      return changed
    }).catch((error) => this.issue(String(error)))
  }

  dropAudio() {
    this.candidates.items = this.candidates.items.filter((item) => !item.proof.audioSource)
  }

  cancelVerification() {
    const id = this.verifying
    if (!id) return
    this.verifying = null
    void this.invoke('cancel_initiative', { id }).catch(() => {})
  }

  observe(perception, watches, proof, image, audio) {
    this.activity = perception.activity || 'unknown'
    const nominated = new Set((perception.matches || []).map((i) => watches[Number(i)]?.id))
    const text = [perception.fact, perception.heard, perception.topic]
      .join(' ')
      .normalize('NFKC')
      .toLowerCase()
    for (const watch of watches) {
      if (proof.at < watch.createdAt) continue
      const last = this.lastCheck.get(watch.id)
      const frame = proof.frameId || proof.eventId
      if (last?.frame === frame && !perception.heard) continue
      const named = watch.targetName && text.includes(watch.targetName.normalize('NFKC').toLowerCase())
      const changed = ['alert', 'turning_point', 'new_content'].includes(perception.change)
      // Keep independent samples of changed frames while a specific promise is open. A tiny
      // status change can be called "minor" by the observer. Only the verifier can settle it.
      if (!nominated.has(watch.id) && !named && !changed && last && proof.at - last.at < 1400) continue
      this.lastCheck.set(watch.id, { at: proof.at, frame })
      this.lastCheckStatus = '후보 관찰 · ' + new Date(proof.at).toLocaleTimeString('ko-KR')
      const signature = proof.audioEnd ? [proof.frameId, proof.audioEnd].join('-') : proof.frameId
      this.candidates.offer(watch.id, proof, image, signature, audio?.wavBase64, nominated.has(watch.id))
    }
    this.wake()
  }

  wake(delay = 0) {
    if (this.running) return
    if (!this.candidates.items.length && !this.memory.watches.some((w) => w.status === 'confirmed')) return
    const due = performance.now() + delay
    if (this.timer && this.nextWake <= due) return
    clearTimeout(this.timer)
    this.nextWake = due
    this.timer = setTimeout(() => {
      this.timer = null
      void this.drain()
    }, delay)
  }

  async drain() {
    if (this.running) return
    this.running = true
    let again = 350
    let verificationId
    try {
      const ctx = this.context()
      const confirmed = this.memory.watches.find((w) => w.status === 'confirmed' && !w.revoked)
      if (confirmed && !this.occupied()) {
        await this.beforeDeliver?.()
        if (this.occupied() || ctx.sessionId !== this.sessionId) return
        const result = await this.invoke('deliver_session_notice', {
          sessionId: ctx.sessionId,
          watchId: confirmed.id,
        })
        if (ctx.sessionId === this.sessionId) {
          if (result.memory.revision >= this.memory.revision) this.memory = result.memory
          if (result.message) this.present(result.message)
        }
        again = 0
        return
      }
      const item = this.candidates.next()
      if (!item) return
      const watch = this.watching.find((w) => w.id === item.watchId)
      if (!watch || ctx.shareId !== item.proof.shareId) {
        this.candidates.remove(item)
        again = 0
        return
      }
      if (!this.canVerify(item)) return
      verificationId = crypto.randomUUID()
      this.verifying = verificationId
      const verdict = await this.invoke('verify_watch_event', {
        id: verificationId,
        condition: JSON.stringify({
          condition: watch.subject,
          target: watch.targetName,
          expectedOutcome: watch.expectedOutcome || null,
        }),
        proof: item.proof,
        image: item.image || null,
        audio: item.audio || null,
      })
      if (!verdict || this.verifying !== verificationId) return
      if (
        ctx.sessionId !== this.sessionId ||
        ctx.shareId !== this.context().shareId ||
        (item.proof.audioSource && ctx.audioToken !== this.context().audioToken)
      )
        return
      if (verdict.outputIssue) {
        this.lastCheckStatus = verdict.outputIssue + ' · 다음 관찰 대기'
        this.issue(this.lastCheckStatus)
        this.candidates.remove(item)
        again = 0
        return
      }
      this.lastCheckStatus =
        { fulfilled: '조건 대조 중', not_yet: '아직 조건 미충족', uncertain: '근거 불확실' }[verdict.verdict] ||
        '판정 대기'
      const saved = await this.write(ctx.sessionId, (memory) =>
        this.verifying === verificationId && confirmWatch(memory, item, verdict, this.context()))
      if (verdict.verdict === 'fulfilled') this.lastCheckStatus = saved ? '조건 확인' : '대상 또는 상태 불일치'
      this.candidates.remove(item)
      if (saved && !this.occupied()) again = 0
    } catch (error) {
      again = 3000
      this.issue(String(error))
    } finally {
      if (verificationId && this.verifying === verificationId) this.verifying = null
      this.running = false
      this.wake(again)
    }
  }

  clearReaction() {
    clearTimeout(this.reactionTimer)
    this.reactionTimer = null
  }

  recordComment() {
    this.clearReaction()
    const ctx = this.context()
    const activity = this.activity
    if (!ctx.shareId || activity === 'unknown') return
    this.reactionTimer = setTimeout(() => {
      if (this.context().shareId === ctx.shareId && this.activity === activity && !this.occupied())
        void this.react(activity, 1).catch((error) => this.issue(String(error)))
    }, 90_000)
  }

  react(activity, amount) {
    this.clearReaction()
    return this.write(this.sessionId, (memory) => applyFeedback(memory, activity, amount))
  }
}
