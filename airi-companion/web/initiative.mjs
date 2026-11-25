function normalizeForSimilarity(text) {
  return String(text || '')
    .toLowerCase()
    .replace(/[\s"'`“”‘’.,!?()[\]{}:;~·\-_/]+/g, '')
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

export function isBoilerplateFiller(text) {
  const clean = String(text || '').trim()
  if (!clean) return true
  const stripped = clean
    .replace(/^(와|우와|오|어머|헉|음|지금|현재|방금)[,!\s]*/u, '')
    .replace(/(정말|되게|너무|엄청|엄청난|뭔가|진짜|확|더|좀|아주)\s*/gu, '')
  const genericPatterns = [
    /^(이\s*)?(게임|화면|영상|캐릭터|캐릭터들|표정|장면|제목|이야기|분위기).*(강렬|역동적|고조|진지|긴장감|박진감|엄청난\s*힘).{0,14}$/u,
    /^(잔잔한\s*)?(음악|배경음악|노래|게임\s*영상).*(잔잔|분위기|재생되고\s*있).{0,14}$/u,
    /^유튜브\s*(쇼츠|영상)이?\s*재생되고\s*있.{0,8}$/u,
  ]
  return clean.length <= 58 && genericPatterns.some(pattern => pattern.test(stripped))
}

export class WorkingMemory {
  constructor(limit = 5) {
    this.limit = limit
    this.entries = []
  }

  record(at, memo) {
    const clean = String(memo || '').trim().slice(0, 100)
    if (!clean) return false
    const last = this.entries.at(-1)
    if (last && messageSimilarity(last.memo, clean) >= 0.65) {
      last.at = at
      return false
    }
    this.entries.push({ at, memo: clean })
    if (this.entries.length > this.limit) this.entries.shift()
    return true
  }

  latest() {
    return this.entries.at(-1)?.memo || ''
  }

  formatForPrompt() {
    if (!this.entries.length) return ''
    return this.entries
      .map(item => `- [${new Date(item.at).toLocaleTimeString('ko-KR')}] ${item.memo}`)
      .join('\n')
  }

  clear() {
    this.entries = []
  }
}

export class InitiativePolicy {
  constructor(now, startIndex = 0, options = {}) {
    this.mode = options.mode === 'briefing' ? 'briefing' : 'watch'
    this.goal = String(options.goal || '').trim()
    this.durationSec = Number(options.durationSec || 0)
    this.briefingUntil = this.mode === 'briefing' && this.durationSec > 0
      ? now + this.durationSec * 1000
      : 0
    this.nextCheck = now + (this.mode === 'briefing' ? 2200 : 3500)
    this.lastEvent = ''
    this.lastMessage = ''
    this.recentMessages = []
    this.lastFrameId = ''
    this.lastSpeechText = ''
    this.lastAudioSeq = 0
    this.lastCommentAt = 0
    this.lastObservedAt = 0
    this.lastSilentAt = 0
    this.lastSceneCutAt = 0
    this.sceneSwitchPending = false
    this.lastTrigger = ''
    this.audioHint = ''
    this.memory = new WorkingMemory(5)
    this.fulfilledIndex = startIndex
    this.triggeredCount = 0
    this.briefingCompleted = false
  }

  notifySceneSwitch(now) {
    this.lastSceneCutAt = Math.max(this.lastSceneCutAt, now)
    this.sceneSwitchPending = true
    this.audioHint = ''
    // Bypass long cooldowns on major Reel swipes / tab switches; wait only 450ms for motion to settle.
    this.nextCheck = Math.min(this.nextCheck, now + 450)
  }

  markChatAnswered(index) {
    this.fulfilledIndex = Math.max(this.fulfilledIndex, Number(index || 0))
  }

  configure(now, options = {}) {
    if (options.mode) this.mode = options.mode === 'briefing' ? 'briefing' : 'watch'
    if (options.goal !== undefined) this.goal = String(options.goal || '').trim()
    if (options.durationSec !== undefined) this.durationSec = Number(options.durationSec || 0)
    this.briefingUntil = this.mode === 'briefing' && this.durationSec > 0
      ? now + this.durationSec * 1000
      : 0
    this.briefingCompleted = false
    this.lastEvent = ''
    this.nextCheck = now + (this.mode === 'briefing' ? 1800 : 3000)
  }

  recordMemo(memo, now) {
    this.lastObservedAt = Math.max(this.lastObservedAt, now)
    return this.memory.record(now, memo)
  }

  silentCandidate(now, { frame, liveAudio = null, audioActive = false, catchUp = false } = {}) {
    const gap = catchUp ? 2500 : 3800
    if (now - Math.max(this.lastObservedAt, this.lastSilentAt) < gap) return false
    const hasNewAudio = Boolean(
      (liveAudio && liveAudio.endMs > this.lastObservedAt && now - liveAudio.endMs <= 8000) ||
      audioActive
    )
    const hasNewFrame = Boolean(
      frame &&
      frame.capturedAt > this.lastObservedAt &&
      (frame.changedPixels >= 0.04 || catchUp)
    )
    if (!hasNewAudio && !hasNewFrame) return false
    this.lastSilentAt = now
    return true
  }

  candidate(now, { frame, decision, sounds = [], dialogue = [], newSpeech = [], liveAudio = null, audioActive = false } = {}) {
    if (this.mode === 'briefing' && this.briefingUntil > 0 && now >= this.briefingUntil) {
      this.mode = 'watch'
      this.briefingUntil = 0
      this.briefingCompleted = true
      this.nextCheck = now + 7000
      return false
    }
    const recent = (time) => time <= now && now - time <= 12000
    // Priority 0 (Vision-Immediate): major scene transition (Reel swipe / tab switch) reacts without waiting for audio.
    if (
      this.sceneSwitchPending &&
      now >= this.nextCheck &&
      frame &&
      recent(frame.capturedAt) &&
      (!this.lastCommentAt || now - this.lastCommentAt >= 1800)
    ) {
      this.sceneSwitchPending = false
      this.lastTrigger = 'scene-switch'
      this.lastFrameId = frame.id
      this.lastEvent = JSON.stringify(['scene-switch', frame.id])
      this.nextCheck = now + (this.mode === 'briefing' ? 3500 : 6500)
      return true
    }

    // Track 1 (Audio Enrichment): enrich understanding when a speech/SFX phrase finishes on the SAME scene.
    const minAudioGap = this.mode === 'briefing' ? 3500 : 5000
    if (
      liveAudio &&
      liveAudio.seq > this.lastAudioSeq &&
      liveAudio.endMs > this.lastSceneCutAt &&
      liveAudio.startMs + 250 >= this.lastSceneCutAt &&
      now - liveAudio.endMs <= 8000 &&
      (!this.lastCommentAt || now - this.lastCommentAt >= minAudioGap)
    ) {
      this.lastAudioSeq = liveAudio.seq
      this.lastTrigger = 'audio'
      this.lastEvent = JSON.stringify(['live-audio', liveAudio.seq])
      this.nextCheck = now + (this.mode === 'briefing' ? 4000 : 7500)
      return true
    }
    // Fallback (Whisper text / SRT captions)
    const freshSpeechText = newSpeech
      .map(item => String(item.text || '').trim())
      .filter(Boolean)
      .join(' ')
    if (freshSpeechText && freshSpeechText !== this.lastSpeechText && (!this.lastCommentAt || now - this.lastCommentAt >= 4500)) {
      this.lastSpeechText = freshSpeechText
      this.lastTrigger = 'speech'
      this.lastEvent = JSON.stringify(['speech', freshSpeechText])
      this.nextCheck = now + (this.mode === 'briefing' ? 4000 : 7500)
      return true
    }

    if (now < this.nextCheck) return false

    const hasVisualChange = Boolean(
      frame &&
      recent(frame.capturedAt) &&
      frame.id !== this.lastFrameId &&
      (frame.changedPixels >= (this.mode === 'briefing' ? 0.03 : 0.04) || this.triggeredCount === 0)
    )
    const hasDecisionSignal = Boolean(
      decision &&
      recent(decision.capturedAt) &&
      (decision.needsAnalysis || decision.activity === 'transition' || (this.goal && decision.activity === 'movement'))
    )
    const labels = [...new Set(sounds.filter(s => recent(s.at)).flatMap(s => s.labels))]
      .filter(s => !['Speech', 'Silence'].includes(s)).sort()
    const line = dialogue.filter(d => recent(d.end)).at(-1)?.text || ''
    const hasNewLine = Boolean(line && line !== this.lastSpeechText)

    if (this.mode === 'briefing') {
      if (!audioActive && !hasVisualChange && !hasDecisionSignal && !hasNewLine && !labels.length) {
        this.nextCheck = now + 1800
        return false
      }
      const frameTag = frame?.id || (decision && recent(decision.capturedAt) ? String(decision.capturedAt) : 'tick-' + Math.floor(now / 3500))
      const event = JSON.stringify(['briefing', frameTag, line, labels, Boolean(audioActive)])
      if (event === this.lastEvent && !audioActive) return false
      this.lastTrigger = 'briefing'
      this.lastEvent = event
      if (frame?.id) this.lastFrameId = frame.id
      this.nextCheck = now + 4000
      return true
    }

    // Watch mode: let the main VLM inspect on meaningful shifts or live sound and decide whether to speak.
    if (!audioActive && !hasVisualChange && !hasDecisionSignal && !hasNewLine && !labels.length) {
      this.lastEvent = ''
      this.nextCheck = now + 2800
      return false
    }
    const frameTag = frame?.id || 'tick-' + Math.floor(now / 5000)
    const event = JSON.stringify(['watch', frameTag, hasDecisionSignal, labels, line, Boolean(audioActive)])
    if (event === this.lastEvent && !audioActive) return false
    this.lastTrigger = 'watch'
    this.lastEvent = event
    if (frame?.id) this.lastFrameId = frame.id
    this.nextCheck = now + (this.goal ? 7500 : 8500)
    return true
  }

  applyOutcome(outcome, now, fulfilledIndex = this.fulfilledIndex) {
    this.lastObservedAt = Math.max(this.lastObservedAt, now)
    if (!outcome) {
      this.skip(now)
      return null
    }
    if (outcome.memo) {
      this.memory.record(now, outcome.memo)
    }
    const score = Number(outcome.score || 0)
    const threshold = this.mode === 'briefing'
      ? 5
      : (this.lastCommentAt && now - this.lastCommentAt >= 16000 ? 6 : 7)
    const clean = String(outcome.message || '').trim()
    if (!outcome.speak || !clean || score < threshold) {
      this.skip(now)
      return null
    }
    if (score < 8 && isBoilerplateFiller(clean)) {
      this.skip(now)
      return null
    }
    if (!this.accept(clean, now, fulfilledIndex)) {
      this.skip(now)
      return null
    }
    return clean
  }

  skip(now) {
    // VLM chose to stay silent (while still updating WorkingMemory).
    this.nextCheck = now + (this.mode === 'briefing' ? 3200 : 4800)
  }

  retry(now) {
    this.lastEvent = ''
    this.lastSpeechText = ''
    this.lastAudioSeq = Math.max(0, this.lastAudioSeq - 1)
    this.nextCheck = now + (this.mode === 'briefing' ? 2500 : 4000)
  }

  accept(message, now, fulfilledIndex = this.fulfilledIndex) {
    const clean = String(message || '').trim()
    if (!clean || this.lastMessage === clean) return false
    if (this.recentMessages.some(prev => messageSimilarity(prev, clean) >= 0.58)) return false
    this.lastMessage = clean
    this.recentMessages.push(clean)
    if (this.recentMessages.length > 3) this.recentMessages.shift()
    this.lastCommentAt = now
    if (this.mode === 'briefing') {
      this.nextCheck = now + 4000
    } else if (this.goal) {
      this.nextCheck = now + 8500
    } else {
      this.nextCheck = now + 9500
      this.fulfilledIndex = Math.max(this.fulfilledIndex, fulfilledIndex)
    }
    this.triggeredCount += 1
    return true
  }

  activeConversation(messages, sessionStart = 0) {
    const floor = Math.max(sessionStart, this.fulfilledIndex, messages.length - 6, 0)
    return messages.slice(floor).map(m => ({
      role: m.role,
      text: String(m.content).slice(-500),
    }))
  }
}
