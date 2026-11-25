import assert from 'node:assert/strict'
import test from 'node:test'
import { ConversationEvents } from '../web/conversation-events.mjs'
import { VideoBlocks } from '../web/live-video.mjs'
import { commentExpiry } from '../web/media-time.mjs'
import { ProactiveDirector, liveCutPair, videoNominationIssue } from '../web/proactive-agent.mjs'
import { createProactiveTrace } from '../web/proactive-trace.mjs'

const clip = (start, hashes, scope = 'p') => ({ start, end: start + 2000, scope, bytes: 200,
  packets: hashes.map(hash => ({ hash })) })

test('two local frames nominate a fresh cut, never a repeat, camera pan or capture gap', () => {
  const a = { image: 'before', sampleHash: 'a', importanceScope: 'window', capturedAt: 5000 }
  const b = { ...a, image: 'after', sampleHash: 'b', capturedAt: 5500, motion: { kind: 'cut' } }
  assert.ok(liveCutPair(a, b))
  assert.ok(!liveCutPair(a, { ...b, sampleHash: 'a' }))
  assert.ok(!liveCutPair(a, { ...b, importanceScope: 'other' }))
  assert.ok(!liveCutPair(a, { ...b, motion: { kind: 'gap' }, changedPixels: 1 }))
  assert.ok(!liveCutPair(a, { ...b, motion: { kind: 'motion', globalMotion: true }, changedPixels: 0.8 }))
  assert.ok(!liveCutPair(a, b, 5200))
})

test('unchanged means every frame matches the immediately preceding successful clip in this source', () => {
  const queue = new VideoBlocks()
  queue.add(clip(1000, [7, 8]))
  queue.finish(queue.take(3000), true)
  queue.add(clip(3000, [8, 8, 8]))
  const frozen = queue.take(5000)
  assert.equal(queue.repeatsPreviousPixels(frozen), true)
  queue.finish(frozen, true)
  queue.add(clip(5000, [8, 2, 8]))
  const flash = queue.take(7000)
  assert.equal(queue.repeatsPreviousPixels(flash), false)
  queue.finish(flash, true)
  queue.add(clip(7000, [8, 8], 'other'))
  assert.equal(queue.repeatsPreviousPixels(queue.take(9000)), false)
})

test('rephrasing a frozen scene cannot nominate it; a small new result still can', () => {
  const previous = { visual: { text: '수치 75', state: 'observed' } }
  const response = { fact: '수치 76', change: 'minor', state: 'observed', commentDelta: '수치 75 → 수치 76' }
  assert.equal(videoNominationIssue(response, true, previous, null), 'identical_video')
  assert.equal(videoNominationIssue(response, false, previous, null), null)
  assert.equal(videoNominationIssue({ ...response, commentDelta: '' }, false, previous, null), 'no_new_evidence')
  assert.equal(videoNominationIssue(response, false, previous, response.commentDelta), 'repeated_delta')
  assert.equal(videoNominationIssue({ ...response, commentDelta: '두 사람 → 인물 클로즈업' },
    false, previous, null), 'delta_not_in_observation')
  const director = new ProactiveDirector()
  assert.equal(director.onSensoryPerception(response, 4000, { nominationIssue: 'identical_video' }), null)
  assert.equal(director.memory.latest(), response.fact)
})

test('the previous clip ending exactly at this start is passed to the observer', () => {
  const rows = [1000, 2000, 3000, 4000].map(at => ({ id: String(at), at, committedAt: at + 100,
    shareId: 'a', source: 'x', visual: { text: String(at) }, audio: [] }))
  const events = new ConversationEvents('session', rows)
  const opts = { start: 3000, cutoff: 4010, from: 0, shareId: 'a', source: 'x' }
  assert.deepEqual(events.previousViews(opts).map(v => v.at), [2000, 3000])
  assert.deepEqual(events.previousViews({ ...opts, cutoff: 2900 }).map(v => v.at), [1000, 2000])
  assert.deepEqual(events.previousViews({ ...opts, source: 'other' }), [])
})

test('under load a fresh clip gets a turn, then the missing history is reviewed without a stale comment', () => {
  const q = new VideoBlocks()
  for (let at = 1000; at < 17000; at += 2000) q.add(clip(at, [1, 2]))
  const live = q.take(17000, true)
  assert.equal(live.end, 17000)
  assert.equal(live.blocks.length, 1)
  q.finish(live, true)
  const history = q.take(17100, true)
  assert.equal(history.start, 1000)
  assert.equal(history.historical, true)
})

test('an almost still video with reworded state endings is quiet while a changed count is kept', () => {
  const event = { fact:'진행 상태', change:'minor', state:'observed',
    commentDelta:'남성이 실내에서 카메라를 응시하며 이야기하고 있 → 남성이 실내에서 카메라를 응시하며 이야기하고 있다.' }
  assert.equal(videoNominationIssue(event, false, null, null, false, true), 'restated_on_stable_video')
  event.commentDelta = '현재 진행률은 95퍼센트 → 현재 진행률은 96퍼센트'
  event.fact = '현재 진행률은 96퍼센트다.'
  assert.equal(videoNominationIssue(event, false, null, null, false, true), null)
})

test('time-anchored commentary can finish after a cut; current alerts and old evidence expire', () => {
  const samples = [{ at: 9400, frame: { capturedAt: 9400, changedPixels: 0.8 } }]
  assert.equal(commentExpiry(samples, 1000, 12_500, 5000, { recentEvent: true, requestedAt: 8800 }), null)
  assert.equal(commentExpiry(samples, 1000, 12_500, 5000, { requestedAt: 8800 }), 'scene_changed')
  assert.equal(commentExpiry(samples, 1000, 12_500, 5000, { recentEvent: true }), 'review_expired')
  assert.equal(commentExpiry(samples, 1000, 16_001, 5000, { recentEvent: true, requestedAt: 8800 }), 'capture_expired')
})

test('a decision and a later app rejection have separate ordered records; each candidate ends once', async () => {
  const rows = [], start = createProactiveTrace(async entry => rows.push(entry), () => 2000, assert.fail)
  const trace = start('share', 'event', 1000, 1500)
  trace('deferred', 'user_typing'); trace('deferred', 'user_typing')
  trace('decision_requested', 'recent_event')
  trace('model_decision', 'e4b', { action: 'speak' })
  trace('end', 'capture_expired'); trace('end', 'delivered')
  await new Promise(resolve => setImmediate(resolve))
  assert.deepEqual(rows.map(r => r.reason), ['user_typing', 'recent_event', 'e4b', 'capture_expired'])
  assert.equal(rows[2].action, 'speak')
})
