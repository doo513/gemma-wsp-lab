export const REVIEW_THRESHOLD = 0.75

export function cosine(a, b) {
  if (!a || !b || a.length !== b.length) return -1
  let dot = 0
  let normA = 0
  let normB = 0
  for (let i = 0; i < a.length; i++) {
    dot += a[i] * b[i]
    normA += a[i] * a[i]
    normB += b[i] * b[i]
  }
  return dot / (Math.sqrt(normA * normB) || 1)
}

const clamp = value => Math.max(0, Math.min(1, value))
const distance = (frame, other) => other?.vector ? Math.max(0, 1 - cosine(frame.vector, other.vector)) : 0

export function motionImportance(frame) {
  if (frame.motion?.kind === 'cut' || frame.changedPixels >= 0.35) return 1
  if (frame.motion?.kind === 'motion' && !frame.motion.globalMotion && frame.motion.quality >= 0.65) {
    return clamp(frame.changedPixels / 0.18)
  }
  return 0
}

export class VisualImportance {
  scope = Symbol()
  previous = null
  anchor = null
  context = null
  confirmedAt = 0
  confirmedHash = null

  score(frame) {
    if (this.anchor && !this.anchor.vector && this.anchor.sampleHash === frame.sampleHash) {
      this.anchor.vector = frame.vector
    }
    const previous = this.previous
    const anchor = this.anchor
    const scene = clamp(Math.max(motionImportance(frame), distance(frame, previous) / 0.18, distance(frame, anchor) / 0.22))
    const relevance = this.context ? cosine(frame.vector, this.context) : -1
    const baseline = [anchor, previous].filter(item => item?.vector)
      .map(item => cosine(item.vector, this.context))
    // A relevant change qualifies even when the overall scene stays visually similar.
    const content = relevance > 0.12 && baseline.length
      ? clamp((relevance - Math.min(...baseline)) / 0.06)
      : 0
    this.previous = frame
    return { scene, content }
  }

  confirm(frame) {
    if (frame.capturedAt < this.confirmedAt) return false
    this.anchor = frame
    this.confirmedAt = frame.capturedAt
    this.confirmedHash = frame.sampleHash
    return true
  }
}

export function needsVisualReview(scores) {
  return scores.scene >= REVIEW_THRESHOLD || scores.content >= REVIEW_THRESHOLD
}
