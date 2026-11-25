import assert from 'node:assert/strict'
import test from 'node:test'
import { VisualImportance, needsVisualReview, REVIEW_THRESHOLD } from '../web/visual-importance.mjs'

const sample = (sampleHash, vector, capturedAt) => ({ sampleHash, vector, capturedAt, changedPixels: 0.01 })

test('a transition can qualify on scene importance before there is any semantic context', () => {
  const importance = new VisualImportance()
  const known = sample('a', [1, 0, 0], 1000)
  importance.score(known)
  importance.confirm(known)
  const scores = importance.score(sample('b', [0, 0, 1], 2000))
  assert.ok(scores.scene >= REVIEW_THRESHOLD)
  assert.equal(scores.content, 0)
  assert.ok(needsVisualReview(scores))
})

test('content affinity can independently qualify a near-identical scene', () => {
  const importance = new VisualImportance()
  const known = sample('a', [Math.sqrt(0.96), 0.2, 0], 1000)
  importance.context = [0, 1, 0]
  importance.score(known)
  importance.confirm(known)
  const clue = sample('b', [Math.sqrt(0.91), 0.3, 0], 2000)
  const scores = importance.score(clue)
  assert.ok(scores.scene < REVIEW_THRESHOLD)
  assert.ok(scores.content >= REVIEW_THRESHOLD)
  assert.ok(needsVisualReview(scores))
  importance.confirm(clue)
  assert.equal(needsVisualReview(importance.score(sample('c', clue.vector, 3000))), false)
  assert.equal(importance.confirm(known), false)
})
