const KOREAN_STOPWORDS = new Set([
  '진짜', '정말', '너무', '완전', '방금', '지금', '조금', '약간', '아까',
  '갑자기', '역시', '그런데', '근데', '그리고', '그냥', '일단', '다시',
  '여기', '거기', '이거', '저거', '그거', '뭔가', '되게', '엄청', '아주',
  '계속', '자꾸', '결국', '바로', '먼저', '같이', '함께', '오늘', '이번',
  '있는', '있네', '있어', '하는', '하네', '했네', '했어', '같아', '같네',
  '보여', '보이네', '같은', '중인', '중이네', '나오네', '나왔네', '나왔어',
])

const KOREAN_SUFFIX_RE = /(?:께서|에서|부터|까지|처럼|한테|으로|에게|이라|라고|하고|이고|면서|지만|는데|네요|아요|어요|해요|예요|이에요|같아요|같네요|있어요|있네요|합니다|입니다|군요|네요|구나|잖아|거든|던데|들은|들을|들이|들의|들은|은|는|이|가|을|를|의|에|로|과|와|도|만|들)$/u

function normalizeForSimilarity(text) {
  return String(text || '')
    .toLowerCase()
    .replace(/[\s"'`“”‘’.,!?()[\]{}:;~·\-_/]+/g, '')
}

export function videoNominationIssue(perception, samePixels, previous, previousDelta, initialStill = false, steady = false) {
  if (samePixels) return 'identical_video'
  if (initialStill && !previous && perception.change !== 'alert') return 'initial_still'
  if (!perception.commentDelta?.trim()) return 'no_new_evidence'
  const [before, after] = perception.commentDelta.split(' → ')
  if (after && normalizeForSimilarity(before) === normalizeForSimilarity(after)) return 'no_change_in_delta'
  if (steady && after && (before.match(/\d+/g) || []).join('/') === (after.match(/\d+/g) || []).join('/') &&
      messageSimilarity(before, after) >= 0.74) return 'restated_on_stable_video'
  if (perception.change === 'same') return 'unchanged_observation'
  if (after && !normalizeForSimilarity(perception.fact).includes(normalizeForSimilarity(after))) return 'delta_not_in_observation'
  const last = previous?.visual
  if (last && last.state === perception.state && normalizeForSimilarity(last.text) === normalizeForSimilarity(perception.fact) &&
      normalizeForSimilarity(last.text) === normalizeForSimilarity(after || perception.commentDelta)) return 'repeated_observation'
  if (previousDelta && normalizeForSimilarity(previousDelta) === normalizeForSimilarity(perception.commentDelta)) return 'repeated_delta'
  return null
}

// A motion detector only proposes a comparison. The output model sees both frames.
export function liveCutPair(previous, frame, lastSignalAt = 0) {
  if (!previous?.image || !frame?.image || previous.importanceScope !== frame.importanceScope ||
      previous.sampleHash === frame.sampleHash || frame.motion?.kind === 'gap' ||
      frame.capturedAt <= previous.capturedAt || frame.capturedAt - lastSignalAt < 1400) return false
  return frame.motion?.kind === 'cut' || (frame.changedPixels >= 0.35 && !frame.motion?.globalMotion)
}

export function messageSimilarity(a, b) {
  const left = normalizeForSimilarity(a)
  const right = normalizeForSimilarity(b)
  if (!left || !right) return 0
  if (left === right) return 1
  if (left.length < 2 || right.length < 2) return left === right ? 1 : 0
  const bigrams = str => {
    const set = new Set()
    for (let i = 0; i < str.length - 1; i += 1) set.add(str.slice(i, i + 2))
    return set
  }
  const setA = bigrams(left)
  const setB = bigrams(right)
  let shared = 0
  for (const gram of setA) {
    if (setB.has(gram)) shared += 1
  }
  const union = setA.size + setB.size - shared
  return union ? shared / union : 0
}

export function extractTopicKeywords(text) {
  const rawTokens = String(text || '')
    .toLowerCase()
    .replace(/[^0-9a-z가-힣\s]+/gu, ' ')
    .split(/\s+/)
    .filter(Boolean)
  const out = new Set()
  for (let tok of rawTokens) {
    if (tok.length >= 3) {
      const stripped = tok.replace(KOREAN_SUFFIX_RE, '')
      if (stripped.length >= 2) tok = stripped
    }
    if (tok.length < 2 || KOREAN_STOPWORDS.has(tok)) continue
    out.add(tok)
  }
  return out
}

export function topicOverlap(a, b) {
  const setA = extractTopicKeywords(a)
  const setB = extractTopicKeywords(b)
  if (!setA.size || !setB.size) return 0
  let shared = 0
  for (const kw of setA) {
    if (setB.has(kw)) {
      shared += 1
      continue
    }
    // Stem prefix match for Korean verbs/nouns (e.g. "갈등" vs "갈등이", "격려" vs "격려하")
    for (const other of setB) {
      if (kw.length >= 2 && other.length >= 2 && (kw.startsWith(other) || other.startsWith(kw))) {
        shared += 1
        break
      }
    }
  }
  const denom = Math.min(setA.size, setB.size)
  return denom ? shared / denom : 0
}

export function isAwkwardAiFiller(text) {
  const clean = String(text || '').trim()
  if (!clean) return true
  const stripped = clean
    .replace(/^(와|우와|오|어머|헉|음|지금|현재|방금)[,!\s]*/u, '')
    .replace(/(정말|되게|너무|엄청|엄청난|뭔가|진짜|확|더|좀|아주)\s*/gu, '')

  const awkwardPatterns = [
    /자세히\s*(들려주실|말해주실|알려주실|설명해주실)/u,
    /무슨\s*일\s*(때문에|인가요|이\s*있길래|이신가요)/u,
    /어떤\s*(분이신가요|내용에\s*대해|작업\s*중이신가요|프로젝트를\s*진행)/u,
    /(참|정말|너무)\s*보기\s*좋(네요|아요|다)/u,
    /궁금(하네요|합니다|해지네요)[.!?]?$/u,
    /것\s*같아요[.!]?\s*[^.!?]{0,40}\?/u,
    /^(이\s*)?(게임|화면|영상|캐릭터|캐릭터들|표정|장면|제목|이야기|분위기).*(강렬|역동적|고조|진지|긴장감|박진감|엄청난\s*힘).{0,14}$/u,
    /^(잔잔한\s*)?(음악|배경음악|노래|게임\s*영상).*(잔잔|분위기|재생되고\s*있).{0,14}$/u,
    /^유튜브\s*(쇼츠|영상)이?\s*재생되고\s*있.{0,8}$/u,
  ]
  return awkwardPatterns.some(pattern => pattern.test(clean) || (clean.length <= 58 && pattern.test(stripped)))
}

export function normalizeDesktopTitle(title) {
  return String(title || '')
    .replace(/^\(\d+\)\s*/, '')
    .replace(/\s+[-–—]\s+(YouTube|Google Chrome|Microsoft Edge|Chrome|Edge)$/i, '')
    .replace(/\s+/g, ' ')
    .trim()
}

export class WorkingMemory {
  constructor(limit = 6) {
    this.limit = limit
    this.entries = []
  }

  record(at, entry) {
    const obj = typeof entry === 'string'
      ? { fact: entry, heard: '', topic: '', change: 'minor' }
      : (entry || {})
    const fact = String(obj.fact || obj.memo || '').trim().slice(0, 100)
    const heard = String(obj.heard || '').trim().slice(0, 80)
    const topic = String(obj.topic || '').trim().slice(0, 50)
    const change = String(obj.change || 'minor').trim()
    const memo = [fact, heard ? `청취 후보 ${heard}` : ''].filter(Boolean).join(' · ')
    if (!memo) return false

    const index = this.entries.findLastIndex(item => item.at <= at)
    const last = this.entries[index]
    if (last && last.fact === fact && last.heard === heard) {
      return false
    }
    this.entries.splice(index + 1, 0, { at, fact, heard, topic, change, memo })
    if (this.entries.length > this.limit) this.entries.shift()
    return true
  }

  latest() {
    return this.entries.at(-1)?.memo || ''
  }

  latestEntry() {
    return this.entries.at(-1) || null
  }

  formatForPrompt(cutoff = Infinity) {
    if (!this.entries.length) return ''
    return this.entries
      .filter(item => item.at <= cutoff)
      .map(item => `- [${new Date(item.at).toLocaleTimeString('ko-KR')}] ${item.memo}`)
      .join('\n')
  }

  clear() {
    this.entries = []
  }
}

/**
 * AIRI-inspired ContextRegistry with ReplaceSelf buckets and flat narrative bullets
 * (avoids XML wrappers that local 4B-14B models mirror back into replies).
 */
export class AmbientContextBus {
  constructor() {
    this.buckets = new Map()
  }

  set(sourceKey, lines) {
    const clean = (Array.isArray(lines) ? lines : [lines])
      .map(line => String(line || '').trim())
      .filter(Boolean)
    if (!clean.length) {
      this.buckets.delete(sourceKey)
      return
    }
    this.buckets.set(sourceKey, clean)
  }

  clear(sourceKey) {
    this.buckets.delete(sourceKey)
  }

  renderFlatContext() {
    const lines = []
    for (const [sourceKey, items] of this.buckets.entries()) {
      for (const item of items) {
        lines.push(`- ${sourceKey}: ${item}`)
      }
    }
    if (!lines.length) return ''
    return ['[Context]', ...lines].join('\n')
  }
}

/**
 * AIRI VideoNotifyGate-inspired dwell & deduplication gate for desktop window/app/tab focus
 * plus OS idle-to-active / away-return state transition detection.
 */
export class DesktopFocusGate {
  constructor(options = {}) {
    this.dwellMs = Number(options.dwellMs ?? 3000)
    this.returnIdleMs = Number(options.returnIdleMs ?? 300_000)
    this.awayReturnMs = Number(options.awayReturnMs ?? 300_000)
    this.notifiedLimit = Number(options.notifiedLimit ?? 30)

    this.initialized = false
    this.pending = null
    this.lastSettledKey = ''
    this.lastSettled = null
    this.notifiedKeys = new Set()
    this.maxSeenIdleMs = 0
    this.lastNonSelfAt = 0
    this.awaySinceAt = 0
    this.wasSelf = true
  }

  makeKey(appName, title) {
    const app = String(appName || '').trim().toLowerCase()
    const normTitle = normalizeDesktopTitle(title).toLowerCase()
    if (!app && !normTitle) return ''
    return `${app}::${normTitle}`
  }

  observe(snapshot) {
    const sparks = []
    if (!snapshot) return { settled: this.lastSettled, sparks }
    const now = Number(snapshot.capturedAt || Date.now())
    const idleMs = Number(snapshot.idleMs || 0)

    // 1) OS idle -> active return transition (fires at most once per return)
    if (idleMs >= this.returnIdleMs) {
      this.maxSeenIdleMs = Math.max(this.maxSeenIdleMs, idleMs)
    } else if (this.maxSeenIdleMs >= this.returnIdleMs && idleMs < 10_000) {
      const awayMinutes = Math.max(1, Math.round(this.maxSeenIdleMs / 60_000))
      this.maxSeenIdleMs = 0
      sparks.push({
        type: 'spark:user_return',
        source: 'desktop:idle',
        headline: `사용자가 약 ${awayMinutes}분간 자리를 비웠다가 PC로 돌아옴`,
        at: now,
        payload: { awayMinutes, appName: snapshot.appName || '', title: normalizeDesktopTitle(snapshot.title || '') },
      })
    }

    // 2) Private window (password manager / incognito): never inspect or spark
    if (snapshot.private) {
      this.pending = null
      return { settled: this.lastSettled, sparks }
    }

    // 3) Returning focus to AIRI itself after long away session in another app
    if (snapshot.isSelf) {
      this.pending = null
      if (!this.wasSelf && this.awaySinceAt > 0 && now - this.awaySinceAt >= this.awayReturnMs && !sparks.length) {
        const awayMinutes = Math.max(1, Math.round((now - this.awaySinceAt) / 60_000))
        sparks.push({
          type: 'spark:user_return',
          source: 'desktop:self-focus',
          headline: `사용자가 약 ${awayMinutes}분간 다른 작업(${this.lastSettled?.appName || '다른 창'}) 후 AIRI 창으로 돌아옴`,
          at: now,
          payload: { awayMinutes, previousApp: this.lastSettled?.appName || '', previousTitle: this.lastSettled?.title || '' },
        })
      }
      this.wasSelf = true
      this.awaySinceAt = 0
      return { settled: this.lastSettled, sparks }
    }

    if (this.wasSelf) {
      this.awaySinceAt = now
    }
    this.wasSelf = false
    this.lastNonSelfAt = now

    const appName = String(snapshot.appName || '').trim()
    const cleanTitle = normalizeDesktopTitle(snapshot.title || '')
    const key = this.makeKey(appName, cleanTitle)
    if (!key) return { settled: this.lastSettled, sparks }

    // First observed window on startup establishes baseline without sparking.
    if (!this.initialized) {
      this.initialized = true
      this.lastSettledKey = key
      this.lastSettled = { key, appName, title: cleanTitle, rawTitle: snapshot.title || '', sinceAt: now }
      this.notifiedKeys.add(key)
      return { settled: this.lastSettled, sparks }
    }

    if (key === this.lastSettledKey) {
      this.pending = null
      return { settled: this.lastSettled, sparks }
    }

    if (!this.pending || this.pending.key !== key) {
      this.pending = { key, appName, title: cleanTitle, rawTitle: snapshot.title || '', firstSeenAt: now }
      return { settled: this.lastSettled, sparks }
    }

    // Dwell gate: only settle once user genuinely stays >= dwellMs on the new app/tab/video
    if (now - this.pending.firstSeenAt >= this.dwellMs) {
      const previous = this.lastSettled
      const settled = {
        key: this.pending.key,
        appName: this.pending.appName,
        title: this.pending.title,
        rawTitle: this.pending.rawTitle,
        sinceAt: this.pending.firstSeenAt,
      }
      this.lastSettledKey = settled.key
      this.lastSettled = settled
      this.pending = null

      if (!this.notifiedKeys.has(settled.key)) {
        this.notifiedKeys.add(settled.key)
        if (this.notifiedKeys.size > this.notifiedLimit) {
          this.notifiedKeys.delete(this.notifiedKeys.values().next().value)
        }
        sparks.push({
          type: 'spark:context_shift',
          source: 'desktop:focus',
          headline: `활성 창 전환: ${settled.appName}${settled.title ? ` — ${settled.title}` : ''}`,
          at: now,
          payload: {
            appName: settled.appName,
            title: settled.title,
            previousApp: previous?.appName || '',
            previousTitle: previous?.title || '',
          },
        })
      }
    }

    return { settled: this.lastSettled, sparks }
  }
}

/**
 * Beyond AIRI: Agent-owned deferred thoughts & intentions (hold_thought / post-chat followup).
 */
export class AgentMind {
  constructor(limit = 2) {
    this.limit = limit
    this.intentions = []
  }

  add({ kind = 'hold_thought', thought = '', watchFor = '', now = Date.now(), ttlMs = 30 * 60_000 } = {}) {
    const cleanThought = String(thought || '').trim().slice(0, 110)
    const cleanWatch = String(watchFor || '').trim().slice(0, 80)
    if (!cleanThought && !cleanWatch) return null

    this.prune(now)
    // Deduplicate against existing similar intention
    const existingIdx = this.intentions.findIndex(item =>
      (cleanWatch && item.watchFor && topicOverlap(item.watchFor, cleanWatch) >= 0.5) ||
      (cleanThought && item.thought && messageSimilarity(item.thought, cleanThought) >= 0.55)
    )
    const entry = {
      id: `mind-${now}-${Math.random().toString(36).slice(2, 7)}`,
      kind,
      thought: cleanThought,
      watchFor: cleanWatch,
      createdAt: now,
      expiresAt: now + ttlMs,
    }
    if (existingIdx >= 0) {
      this.intentions[existingIdx] = entry
    } else {
      this.intentions.push(entry)
      while (this.intentions.length > this.limit) this.intentions.shift()
    }
    return entry
  }

  prune(now = Date.now()) {
    this.intentions = this.intentions.filter(item => item.expiresAt > now)
  }

  clearByKind(kind) {
    this.intentions = this.intentions.filter(item => item.kind !== kind)
  }

  clearAll() {
    this.intentions = []
  }

  matchEvent({ text = '', eventKind = '', now = Date.now(), minAgeMs = 4000 } = {}) {
    this.prune(now)
    if (!this.intentions.length) return null
    const cleanText = String(text || '').trim()

    for (let i = 0; i < this.intentions.length; i += 1) {
      const item = this.intentions[i]
      if (now - item.createdAt < minAgeMs) continue

      if (eventKind === 'user_return' && (item.kind === 'wait_return' || /복귀|돌아|자리/.test(item.watchFor))) {
        this.intentions.splice(i, 1)
        return item
      }
      if (!cleanText) continue
      const targetText = `${item.watchFor} ${item.thought}`.trim()
      if (!targetText) continue
      const watchKws = extractTopicKeywords(item.watchFor || item.thought)
      const textKws = extractTopicKeywords(cleanText)
      let matched = false
      for (const wk of watchKws) {
        if (textKws.has(wk)) {
          matched = true
          break
        }
        for (const tk of textKws) {
          if (wk.length >= 2 && tk.length >= 2 && (tk.includes(wk) || wk.includes(tk))) {
            matched = true
            break
          }
        }
        if (matched) break
      }
      if (matched) {
        this.intentions.splice(i, 1)
        return item
      }
    }
    return null
  }

  summaryLines() {
    return this.intentions.map(item =>
      `${item.kind}: ${item.thought || '지켜보는 중'}${item.watchFor ? ` (조건: ${item.watchFor})` : ''}`
    )
  }
}

/**
 * Purely event-driven + intention-driven Proactive Agent Director (zero fixed-timer speaking!).
 */
export class ProactiveDirector {
  constructor(now = Date.now(), options = {}) {
    this.mode = options.mode === 'briefing' ? 'briefing' : 'autonomous'
    this.goal = String(options.goal || '').trim()
    this.durationSec = Number(options.durationSec || 0)
    this.briefingUntil = this.mode === 'briefing' && this.durationSec > 0
      ? now + this.durationSec * 1000
      : 0
    this.briefingCompleted = false

    this.contextBus = new AmbientContextBus()
    this.memory = new WorkingMemory(6)
    this.focusGate = new DesktopFocusGate(options.focusGate)
    this.mind = new AgentMind(2)

    this.minSpeakGapMs = Number(options.minSpeakGapMs ?? 12_000)
    this.lastPerceptionAt = 0
    this.lastSpeakAt = 0
    this.lastAudioSeq = 0
    this.lastFrameId = ''
    this.lastVisualAt = 0
    this.recentMessages = []
    this.recentTopics = []
    this.unansweredOffShareCount = 0
    this.fulfilledChatIndex = Number(options.startIndex || 0)
    this.lastDecisionNote = ''
    this.lastPerceiveMs = 0
    this.lastDecideMs = 0
  }

  configure(now, options = {}) {
    if (options.mode) {
      this.mode = options.mode === 'briefing' ? 'briefing' : 'autonomous'
    }
    if (options.goal !== undefined) this.goal = String(options.goal || '').trim()
    if (options.durationSec !== undefined) this.durationSec = Number(options.durationSec || 0)
    this.briefingUntil = this.mode === 'briefing' && this.durationSec > 0
      ? now + this.durationSec * 1000
      : 0
    this.briefingCompleted = false
  }

  checkBriefingExpiry(now) {
    if (this.mode === 'briefing' && this.briefingUntil > 0 && now >= this.briefingUntil) {
      this.mode = 'autonomous'
      this.briefingUntil = 0
      this.briefingCompleted = true
      return true
    }
    return false
  }

  /**
   * Controls ONLY Stage 1 silent sensory digest while Screen Share is ON.
   * Never triggers speaking by itself.
   */
  shouldPerceiveNow(now, { sharing = false, frame = null, observedAt = frame?.capturedAt, maxAge = 12_000, liveAudio = null, audioActive = false, catchUp = false } = {}) {
    if (!sharing) return false
    this.checkBriefingExpiry(now)
    const minGap = catchUp || audioActive ? 1600 : (this.mode === 'briefing' ? 2400 : 3200)
    if (now - this.lastPerceptionAt < minGap) return false

    const hasFreshAudio = Boolean(
      (liveAudio && liveAudio.seq > this.lastAudioSeq && now - liveAudio.endMs <= 8000) ||
      audioActive
    )
    const hasFreshFrame = Boolean(
      frame &&
      observedAt <= now && now - observedAt <= maxAge &&
      frame.id !== this.lastFrameId
    )
    if (!hasFreshAudio && !hasFreshFrame) return false
    this.lastPerceptionAt = now
    return true
  }

  markPerceived(frame, liveAudio, observedAt = frame?.capturedAt) {
    if (liveAudio?.seq) this.lastAudioSeq = Math.max(this.lastAudioSeq, liveAudio.seq)
    if (frame?.id) {
      this.lastFrameId = frame.id
      this.lastVisualAt = Math.max(this.lastVisualAt, observedAt)
    }
  }

  onDesktopSnapshot(snapshot, { sharing = false } = {}) {
    const now = Number(snapshot?.capturedAt || Date.now())
    const { settled, sparks } = this.focusGate.observe(snapshot)

    if (settled && !snapshot?.private) {
      const dwellSec = Math.max(0, Math.round((now - settled.sinceAt) / 1000))
      const desc = `${settled.appName}${settled.title ? ` — ${settled.title}` : ''} (${dwellSec}초 체류)`
      this.contextBus.set('desktop:focus', desc)
    }

    // Check if desktop event satisfies any agent-owned intention (Beyond AIRI)
    const matchedSparks = []
    for (const sp of sparks) {
      const eventKind = sp.type === 'spark:user_return' ? 'user_return' : 'context_shift'
      const matchText = sp.type === 'spark:context_shift'
        ? `${sp.payload?.appName || ''} ${sp.payload?.title || ''}`
        : sp.headline
      const matched = this.mind.matchEvent({ text: matchText, eventKind, now })
      if (matched) {
        matchedSparks.push({
          type: 'spark:intention_matched',
          source: 'agent:mind',
          headline: `기다리던 조건 충족: ${matched.thought || matched.watchFor} (${sp.headline})`,
          at: now,
          urgent: true,
          payload: { intention: matched, triggerSpark: sp },
        })
      } else {
        // Avoid redundant desktop context_shift if screen sharing is active on a different monitor/window unless title truly changed
        if (sp.type === 'spark:context_shift' && sharing && sp.payload?.appName === settled?.appName && !sp.payload?.title) {
          continue
        }
        matchedSparks.push(sp)
      }
    }

    this.syncMindContext(now)
    return matchedSparks
  }

  onSharedWindowTitleChange(newTitle, oldTitle, now = Date.now()) {
    const cleanNew = normalizeDesktopTitle(newTitle)
    const cleanOld = normalizeDesktopTitle(oldTitle)
    if (!cleanNew || cleanNew === cleanOld) return null
    this.contextBus.set('desktop:focus', `공유 창 전환 — ${cleanNew}`)
    const matched = this.mind.matchEvent({ text: cleanNew, eventKind: 'context_shift', now })
    this.syncMindContext(now)
    if (matched) {
      return {
        type: 'spark:intention_matched',
        source: 'agent:mind',
        headline: `공유 창이 기다리던 화면으로 전환됨: ${cleanNew} (기억: ${matched.thought})`,
        at: now,
        urgent: true,
        payload: { intention: matched, title: cleanNew, previousTitle: cleanOld },
      }
    }
    return {
      type: 'spark:context_shift',
      source: 'screen:window-title',
      headline: `공유 중인 창/영상 제목이 "${cleanNew}"(으)로 전환됨`,
      at: now,
      payload: { title: cleanNew, previousTitle: cleanOld },
    }
  }

  /**
   * Processes Stage 1 silent perception output.
   * Sends meaningful observations and the observer's new comment candidates to the decision stage.
   */
  onSensoryPerception(perception, now = Date.now(), { audioHint = '', observedAt = now, nominationIssue = null } = {}) {
    // Keep lastPerceptionAt anchored to request start so inference duration does not stretch the cycle gap.
    if (!this.lastPerceptionAt) this.lastPerceptionAt = now
    if (!perception) return null

    const recorded = this.memory.record(observedAt, perception)
    const wmLines = this.memory.entries.slice(-4).map(e => e.memo)
    if (audioHint) wmLines.push(`오디오: ${audioHint}`)
    this.contextBus.set('media:sensory', wmLines)
    if (nominationIssue) {
      this.lastDecisionNote = '관찰 기록 · 새 발화 근거 대기'
      return null
    }

    // 1) Check AgentMind intentions first (Beyond AIRI!)
    const perceptionText = `${perception.fact || ''} ${perception.heard || ''} ${perception.topic || ''}`
    const matched = this.mind.matchEvent({ text: perceptionText, eventKind: 'sensory', now })
    this.syncMindContext(now)
    if (matched) {
      return {
        type: 'spark:intention_matched',
        source: 'agent:mind',
        headline: `지켜보던 순간 도래: ${matched.thought || matched.watchFor} — 방금 상황: ${this.memory.latest()}`,
        at: observedAt,
        urgent: true,
        payload: { intention: matched, perception },
      }
    }

    const stateChanged = recorded && ['confirmed', 'correction'].includes(perception.state)
    const observedChange = perception.change || 'same'
    const change = stateChanged && ['same', 'minor'].includes(observedChange) ? 'turning_point' : observedChange
    const nominated = perception.commentCandidate === true && (recorded || Boolean(perception.commentDelta))
    if (change === 'same' && !nominated) {
      this.lastDecisionNote = '🤫 같은 장면 이어짐'
      return null
    }

    // In normal autonomous mode, ordinary "minor" continuity only updates WorkingMemory silently!
    if (change === 'minor' && this.mode !== 'briefing' && !nominated) {
      this.lastDecisionNote = '🧠 맥락 누적 중'
      return null
    }
    if (change === 'minor' && this.mode === 'briefing' && !recorded) {
      return null
    }

    // Topic cooldown check for repeated turning_point on the exact same ongoing topic
    const topic = String(perception.topic || '').trim()
    if (
      change === 'turning_point' &&
      !nominated &&
      perception.state !== 'correction' &&
      topic &&
      this.recentTopics.slice(-2).some(prev => topicOverlap(prev, topic) >= 0.55) &&
      now - this.lastSpeakAt < 45_000
    ) {
      this.lastDecisionNote = `🤫 같은 주제(${topic}) 이어짐`
      return null
    }

    const labels = {
      new_content: '새 화면·영상 콘텐츠 전환',
      turning_point: '뚜렷한 국면 전환·핵심 대사',
      alert: '경고·오류·감시 목표 적중',
      minor: '실시간 브리핑 전개',
    }
    return {
      type: 'spark:sensory_salience',
      source: 'media:sensory',
      headline: `${nominated ? '관찰 모델이 먼저 말할 후보로 표시함' : labels[change] || '장면 변화'}: ${perception.commentDelta || this.memory.latest()}`,
      at: observedAt,
      urgent: change === 'alert' || this.mode === 'briefing',
      payload: { change, topic, perception },
    }
  }

  onAudioShareStopped() {
    this.memory.clear()
    this.contextBus.clear('media:sensory')
    this.mind.clearByKind('watch_scene')
    this.mind.clearByKind('hold_thought')
    this.lastAudioSeq = 0
    this.lastFrameId = ''
    this.syncMindContext(Date.now())
  }

  onScreenShareStopped() {
    this.onAudioShareStopped()
    this.lastPerceptionAt = 0
    this.lastVisualAt = 0
    if (this.mode === 'briefing') {
      this.mode = 'autonomous'
      this.briefingUntil = 0
    }
    this.syncMindContext(Date.now())
  }

  onUserMessage(now = Date.now(), chatLength = 0) {
    this.unansweredOffShareCount = 0
    this.fulfilledChatIndex = Math.max(this.fulfilledChatIndex, Number(chatLength || 0))
    this.mind.prune(now)
    this.syncMindContext(now)
  }

  onFollowupPlan(plan, now = Date.now()) {
    if (!plan || plan.intent === 'none') return null
    const added = this.mind.add({
      kind: plan.intent,
      thought: plan.thought,
      watchFor: plan.watchFor,
      now,
    })
    if (added) {
      this.lastDecisionNote = `💭 기억 중: ${added.watchFor || added.thought}`
    }
    this.syncMindContext(now)
    return added
  }

  syncMindContext(now = Date.now()) {
    this.mind.prune(now)
    const lines = this.mind.summaryLines()
    if (lines.length) this.contextBus.set('agent:mind', lines)
    else this.contextBus.clear('agent:mind')
  }

  dispatchBlocker(spark, now = Date.now(), {
    sharing = false,
    busy = false,
    speaking = false,
    draftText = '',
    userActiveAt = 0,
    gapFactor = 1,
  } = {}) {
    if (!spark) return 'no_candidate'
    if (busy) return 'user_answer'
    if (speaking) return 'assistant_speaking'
    if (String(draftText || '').trim()) return 'user_typing'
    if (userActiveAt && now - userActiveAt < 3500) return 'recent_user_input'

    // When screen share is OFF, never double-text if user has not responded yet
    if (!sharing && this.unansweredOffShareCount >= 1) return 'awaiting_user'

    // Safety breathing floor (NOT a speaking timer!) to prevent rapid 0.2s bursts
    const minGap = this.mode === 'briefing'
      ? 5500
      : (spark.urgent || spark.type === 'spark:user_return' || spark.type === 'spark:intention_matched' ? 4000 : this.minSpeakGapMs)
    if (this.lastSpeakAt && now - this.lastSpeakAt < minGap * gapFactor) return 'cooldown'

    return null
  }

  canDispatchSpark(spark, now, options) {
    return !this.dispatchBlocker(spark, now, options)
  }

  buildSparkPrompt(spark, { messages = [], sessionChatStart = 0, sharing = false, audioHint = '' } = {}) {
    this.syncMindContext(spark.at || Date.now())

    // Update chat:threads context bucket
    const floor = Math.max(sharing ? sessionChatStart : 0, messages.length - 6, 0)
    const recentChat = messages.slice(floor).map(m =>
      `${m.role === 'user' ? '사용자' : 'AIRI'}: ${String(m.content || '').replace(/\s+/g, ' ').trim().slice(0, 140)}`
    )
    if (recentChat.length) this.contextBus.set('chat:threads', recentChat)
    else this.contextBus.clear('chat:threads')

    const sections = []
    const videoChange = Boolean(spark.payload?.perception?.commentDelta)
    const flatCtx = videoChange
      ? messages.slice(floor).filter(m => m.role === 'user').slice(-2).map(m => '사용자: ' + String(m.content).slice(0, 100)).join('\n')
      : this.contextBus.renderFlatContext()
    if (flatCtx) sections.push(flatCtx)

    sections.push(`[방금 발생한 이벤트 (${spark.type})]\n${spark.headline}`)
    if (this.goal && sharing) {
      sections.push(`[사용자 감시 요청]\n${this.goal}`)
    }
    if (audioHint && sharing) {
      sections.push(`[현재 오디오 상태]\n${audioHint}`)
    }
    if (this.recentMessages.length) {
      sections.push(`[직전 내가 했던 말 (같은 주제·표현 반복 금지)]\n${this.recentMessages.slice(-3).map(m => `- ${m}`).join('\n')}`)
    }
    if (this.mode === 'briefing') {
      sections.push('[모드] 사용자가 실시간 브리핑을 요청한 상태이므로 새로운 전개가 있으면 간결하게 한 문장 말해라.')
    }
    return sections.join('\n\n')
  }

  applySparkDecision(decision, spark, now = Date.now(), { sharing = false } = {}) {
    if (!decision) return { action: 'stay_silent', spoken: null }

    if (decision.action === 'hold_thought') {
      const saved = this.mind.add({
        kind: 'hold_thought',
        thought: decision.thought || decision.reason,
        watchFor: decision.watchFor,
        now,
      })
      this.syncMindContext(now)
      this.lastDecisionNote = `💭 지켜보는 중: ${saved?.watchFor || saved?.thought || decision.reason || '다음 전개 대기'}`
      return { action: 'hold_thought', spoken: null, intention: saved }
    }

    if (decision.action !== 'speak') {
      this.lastDecisionNote = `🤫 ${decision.reason || '지금은 조용히 지켜봄'}`
      return { action: 'stay_silent', spoken: null }
    }

    const clean = String(decision.message || '').trim()
    if (!clean) {
      this.lastDecisionNote = '🤫 빈 발화 생략'
      return { action: 'stay_silent', spoken: null }
    }
    if (isAwkwardAiFiller(clean)) {
      this.lastDecisionNote = '🤫 어색한 AI투 차단'
      return { action: 'stay_silent', spoken: null }
    }
    if (this.recentMessages.some(prev => messageSimilarity(prev, clean) >= 0.48 || topicOverlap(prev, clean) >= 0.50)) {
      this.lastDecisionNote = '🤫 직전 발화와 주제 중복 차단'
      return { action: 'stay_silent', spoken: null }
    }

    this.recentMessages.push(clean)
    if (this.recentMessages.length > 4) this.recentMessages.shift()
    const topic = spark?.payload?.topic || spark?.payload?.title || clean
    if (topic) {
      this.recentTopics.push(topic)
      if (this.recentTopics.length > 4) this.recentTopics.shift()
    }
    this.lastSpeakAt = now
    if (!sharing) this.unansweredOffShareCount += 1
    this.lastDecisionNote = `💬 ${decision.reason || '발화 완료'}`
    return { action: 'speak', spoken: clean }
  }
}
