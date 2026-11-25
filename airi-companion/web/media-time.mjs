// All times use the capture clock. These are scheduling budgets, not model guarantees.
export const LIVE_AUDIO_WINDOW_MS = 2400
const LIVE_INPUT_AGE_MS = 1500
const COMMENT_AGE_MS = 3500
const COMMENT_CAPTURE_LIMIT_MS = 15_000
const COMMENT_REVIEW_LIMIT_MS = 6000
const CUT_FRACTION = 0.35

export function mediaNow() {
  return Math.floor(performance.timeOrigin + performance.now())
}

export function currentSample(samples, at, maxAge = LIVE_INPUT_AGE_MS) {
  return samples.findLast(sample => sample.at <= at && at - sample.at <= maxAge) || null
}

export function audioSample(samples, clip) {
  if (!clip) return null
  const middle = (clip.startMs + clip.endMs) / 2
  let best = null
  for (const sample of samples) {
    if (sample.at < clip.startMs || sample.at > clip.endMs) continue
    if (!best || Math.abs(sample.at - middle) < Math.abs(best.at - middle)) best = sample
  }
  return best
}

export function newerCut(samples, at, until) {
  return samples.some(({frame, at: seen}) => seen <= until &&
    frame.capturedAt > at && frame.changedPixels >= CUT_FRACTION)
}

// A transcript already contains its full interval; only raw live input has a length budget.
export function liveInputs(samples, clip, now, maxDuration = LIVE_AUDIO_WINDOW_MS) {
  const current = currentSample(samples, now)
  if (!clip) return { view: current, audio: null, deferred: null }
  const aligned = audioSample(samples, clip)
  if (clip.endMs > now || now - clip.endMs > LIVE_INPUT_AGE_MS ||
      clip.endMs - clip.startMs > maxDuration + 20 || newerCut(samples, clip.endMs, now)) {
    return { view: current, audio: null, deferred: { clip, view: aligned } }
  }
  if (newerCut(samples, clip.startMs, clip.endMs)) {
    return { view: current, audio: clip, crossedCut: true, deferred: null }
  }
  // A missing visual match is valid audio-only evidence.
  return { view: aligned ? current : null, audio: clip, deferred: null }
}

// Pin the question-time evidence before any async search or model work. One image may
// serve both roles, and the associated observation times still need to reach the model.
export function questionFrames(current, aligned, history = [], limit = 3, cutoff = current?.at ?? Infinity) {
  const chosen = new Map()
  function add(frame, at, role) {
    if (!frame?.image || at > cutoff) return
    const existing = chosen.get(frame.id)
    if (existing) existing.roles.push({ at, role })
    else if (chosen.size < limit) chosen.set(frame.id, { frame, roles: [{ at, role }] })
  }
  if (current) add(current.frame, current.at, '질문을 보낼 때의 화면')
  if (aligned) add(aligned.frame, aligned.at, '대사·오디오 구간에서 관찰한 화면')
  for (const frame of history) {
    if (frame && !chosen.has(frame.id)) add(frame, frame.capturedAt, '이전 장면 참고')
  }
  return [...chosen.values()].sort((a, b) => a.roles[0].at - b.roles[0].at)
}

export function commentExpiry(samples, observedAt, now, readyAt, { recentEvent = false, requestedAt = now } = {}) {
  if (now < observedAt || (readyAt != null && (readyAt < observedAt || now < readyAt))) return 'clock_mismatch'
  if (now - observedAt > (readyAt == null ? COMMENT_AGE_MS : COMMENT_CAPTURE_LIMIT_MS)) return 'capture_expired'
  // Admit the review while fresh. Its runtime still counts against the absolute capture deadline.
  if (readyAt != null && requestedAt - readyAt > COMMENT_REVIEW_LIMIT_MS) return 'review_expired'
  return !recentEvent && newerCut(samples, observedAt, now) ? 'scene_changed' : null
}

export function freshForComment(samples, observedAt, now, readyAt) {
  return !commentExpiry(samples, observedAt, now, readyAt)
}
