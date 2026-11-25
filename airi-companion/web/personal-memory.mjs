export const activities = ['any', 'coding', 'video', 'game', 'reading', 'other', 'unknown']
export const emptyMemory = () => ({ revision: 0, rules: [], watches: [], feedback: {} })

const fold = (value) =>
  String(value || '')
    .normalize('NFKC')
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]+/gu, '')
const trim = (value, size = 240) =>
  String(value || '')
    .trim()
    .slice(0, size)

export function inUserVoice(typed, quote) {
  if (!quote || !typed.includes(quote)) return false
  // Allow a quoted title inside an instruction, but not an instruction inside a quotation.
  const quotes = [...typed.matchAll(/“[^”]*”|‘[^’]*’|「[^」]*」|『[^』]*』|"[^"]*"|`[^`]*`/gu)]
  let start = typed.indexOf(quote)
  while (start !== -1) {
    if (!quotes.some((q) => q.index <= start && q.index + q[0].length >= start + quote.length)) return true
    start = typed.indexOf(quote, start + 1)
  }
  return false
}

export function inScope(rule, { sessionId, shareId, now = Date.now() }) {
  return (
    !rule.revoked &&
    (rule.scope === 'global' || rule.owner === sessionId) &&
    (!rule.until || now < rule.until) &&
    (rule.scope !== 'share' || (shareId && shareId === rule.shareId))
  )
}

export function activeRules(memory, shared, context) {
  return [...(shared?.rules || []), ...memory.rules]
    .filter((rule) => inScope(rule, context))
    .sort((a, b) => a.createdAt - b.createdAt || a.id.localeCompare(b.id))
}

function applicable(activity, rule, conservative) {
  return rule.activity === 'any' || rule.activity === activity || (conservative && activity === 'unknown')
}

export function allowComment(rules, activity, draft = '') {
  let allow = true
  for (const rule of rules) {
    if (!applicable(activity, rule, rule.kind !== 'allow')) continue
    if (rule.kind === 'mute') allow = false
    if (rule.kind === 'allow') allow = true
    if (rule.kind === 'avoid' && draft && fold(rule.subject) && fold(draft).includes(fold(rule.subject)))
      return false
  }
  return allow
}

export function activityGap(memory, shared, activity) {
  if (!activity || activity === 'unknown') return 1
  const score = (memory.feedback[activity] || 0) + (shared?.feedback?.[activity] || 0)
  return Math.min(3, Math.max(0.6, 1 + score / 4))
}

export function applyFeedback(memory, activity, amount) {
  if (!activities.includes(activity) || ['any', 'unknown'].includes(activity)) return false
  memory.feedback[activity] = Math.max(-12, Math.min(12, (memory.feedback[activity] || 0) + amount))
  return true
}

export function applyUserOperations(memory, operations, context) {
  const { sessionId, shareId, source, messageId, typed, now } = context
  let changed = false
  for (const [index, op] of (Array.isArray(operations) ? operations : []).slice(0, 10).entries()) {
    const quote = trim(op.quote, 500)
    if (!inUserVoice(typed, quote)) continue
    const id = messageId + '-' + index
    if (op.kind === 'clarify') {
      const watch = memory.watches.find(
        (w) => w.id === op.targetId && w.status === 'needs_target' && inScope(w, context),
      )
      const name = trim(op.targetName)
      if (watch && name && typed.toLowerCase().includes(name.toLowerCase())) {
        Object.assign(watch, {
          targetName: name,
          status: 'waiting',
          editedAt: now,
          clarification: quote,
          clarificationId: messageId,
        })
        changed = true
      }
      continue
    }
    if (op.kind === 'revoke') {
      const entry = [...memory.rules, ...memory.watches].find((entry) => entry.id === op.targetId)
      if (!entry || entry.revoked || entry.status === 'delivered') continue
      entry.revoked = true
      if (entry.status) entry.status = 'cancelled'
      changed = true
      continue
    }
    if (memory.rules.some((rule) => rule.id === id) || memory.watches.some((w) => w.id === id)) continue
    const scope = ['global', 'today', 'share'].includes(op.scope) ? op.scope : 'session'
    if (scope === 'share' && !shareId) continue
    const midnight = new Date(now)
    midnight.setHours(24, 0, 0, 0)
    const base = {
      id,
      owner: sessionId,
      messageId,
      quote,
      original: typed.slice(0, 1500),
      scope,
      shareId: scope === 'share' ? shareId : null,
      until: scope === 'today' ? +midnight : null,
      activity: activities.includes(op.activity) ? op.activity : 'any',
      subject: trim(op.subject),
      createdAt: now,
    }
    if (op.kind === 'watch' && base.subject) {
      const existing = memory.watches.some(
        (watch) =>
          inScope(watch, context) &&
          ['waiting', 'confirmed'].includes(watch.status) &&
          fold(watch.subject) === fold(base.subject) &&
          watch.source === (source || ''),
      )
      if (existing) continue
      memory.watches.push({
        ...base,
        scope: scope === 'global' ? 'session' : scope,
        source: source || '',
        kind: 'watch',
        referent: op.referent || 'general',
        targetName: trim(op.targetName),
        expectedOutcome: ['success', 'failure'].includes(op.expectedOutcome) ? op.expectedOutcome : null,
        status: op.referent === 'pointing' && !op.targetName ? 'needs_target' : 'waiting',
      })
    } else if (['mute', 'allow', 'avoid', 'preference', 'less', 'more'].includes(op.kind)) {
      if (op.kind === 'avoid' && !base.subject) continue
      memory.rules.push({ ...base, kind: op.kind })
    } else continue
    changed = true
  }
  return changed
}

export function waitingWatches(memory, context) {
  if (!context.shareId) return []
  return memory.watches.filter(
    (watch) =>
      watch.status === 'waiting' &&
      inScope(watch, context) &&
      (!watch.source || watch.source === context.source),
  )
}

// Keep the original moment when output is occupied. An ordinary comment's freshness limit
// does not apply to evidence for a user request. Raw images stay within this live share.
export class WatchCandidates {
  constructor(byteLimit = 32 * 1024 * 1024) {
    this.items = []
    this.keys = new Set()
    this.byteLimit = byteLimit
    this.dropped = 0
  }
  offer(watchId, proof, image, signature, audio, nominated = false) {
    const key = [watchId, proof.shareId, signature || proof.frameId || proof.eventId].join('/')
    if (this.keys.has(key)) return
    const own = this.items.filter((item) => item.watchId === watchId)
    if (own.length >= 4) {
      const replaced = own.find((item) => !item.nominated) || own[1]
      this.items.splice(this.items.indexOf(replaced), 1)
      this.dropped++
    }
    this.keys.add(key)
    this.items.push({ watchId, proof, image, key, audio, nominated })
    let bytes = this.items.reduce(
      (sum, item) => sum + (item.image?.length || 0) + (item.audio?.length || 0),
      0,
    )
    while (this.items.length > 64 || bytes > this.byteLimit) {
      const index = this.items.findIndex((item) => !item.nominated)
      const [removed] = this.items.splice(Math.max(0, index), 1)
      bytes -= (removed.image?.length || 0) + (removed.audio?.length || 0)
      this.dropped++
    }
    if (this.keys.size > 256) this.keys.delete(this.keys.values().next().value)
  }
  next() {
    return this.items.find((item) => item.nominated) || this.items.at(-1)
  }
  remove(item) {
    this.items = this.items.filter((candidate) => candidate !== item)
  }
  clear() {
    this.items = []
    this.keys.clear()
    this.dropped = 0
  }
}

export function confirmWatch(memory, item, verdict, context) {
  const watch = waitingWatches(memory, context).find((entry) => entry.id === item.watchId)
  if (
    !watch ||
    item.proof.shareId !== context.shareId ||
    item.proof.sessionId !== context.sessionId ||
    item.proof.at < Math.max(watch.createdAt, watch.editedAt || 0) ||
    verdict?.verdict !== 'fulfilled' ||
    !trim(verdict.message)
  )
    return false
  const expected = watch.expectedOutcome || verdict.requestedOutcome
  if (['success', 'failure'].includes(expected) && verdict.observedOutcome !== expected) return false
  if (
    watch.targetName &&
    trim(verdict.observedTarget).normalize('NFKC').toLowerCase() !==
      watch.targetName.normalize('NFKC').toLowerCase()
  )
    return false
  watch.status = 'confirmed'
  watch.proof = { ...item.proof, text: trim(verdict.message), sourceKind: 'watch' }
  watch.message = trim(verdict.message, 400)
  return true
}
