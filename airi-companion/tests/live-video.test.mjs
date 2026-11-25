import assert from 'node:assert/strict'
import test from 'node:test'
import { VideoBlocks } from '../web/live-video.mjs'
import { ConversationEvents } from '../web/conversation-events.mjs'

const block = (start, scope = 'window') => ({
  start, end: start + 2000, scope, bytes: 100, packets: Array(8),
})

test('consecutive encoded segments catch up together but never cross a source or a capture gap', () => {
  const queue = new VideoBlocks()
  for (const entry of [block(1000), block(3000), block(5200), block(7200, 'new')]) queue.add(entry)
  const first = queue.take(9300)
  assert.deepEqual([first.start, first.end, first.frames], [1000, 5000, 16])
  queue.finish(first, true)
  assert.equal(queue.take(9300).blocks.length, 1)
  assert.equal(queue.take(9300).scope, 'new')
})

test('one retry retains the original block group while newer video remains eligible', () => {
  const gaps = []
  const queue = new VideoBlocks((start, end) => gaps.push([start, end]))
  queue.add(block(1000))
  const failed = queue.take(3100)
  queue.finish(failed, false, 3100)
  queue.add(block(3000))
  const live = queue.take(5100)
  assert.equal(live.start, 3000)
  queue.finish(live, true)
  const retry = queue.take(5450)
  assert.deepEqual(retry.blocks, failed.blocks)
  queue.finish(retry, false, 6000)
  assert.deepEqual(gaps, [[1000, 3000]])
  assert.equal(queue.take(6500), null)
})

test('pending video expires with an explicit interval and completed video is released quietly', () => {
  const gaps = []
  const queue = new VideoBlocks((start, end) => gaps.push([start, end]))
  queue.add(block(1000))
  queue.finish(queue.take(3100), true)
  queue.add(block(3000))
  queue.prune(36_000)
  assert.equal(queue.bytes, 0)
  assert.deepEqual(gaps, [[3000, 5000]])
})

test('a context rejection splits a group into independent media requests with no carry text', () => {
  const queue = new VideoBlocks()
  queue.add(block(1000))
  queue.add(block(3000))
  assert.equal(queue.reduceContext(queue.take(5000)), true)
  const small = queue.take(5000)
  assert.equal(small.blocks.length, 1)
  assert.equal(small.compact, true)
  assert.equal(queue.reduceContext(small), false)
  queue.finish(small, false)
  assert.equal(queue.take(5000).start, 3000)
})

test('audio inside an earlier clip keeps its own clock and a separately labelled hypothesis', () => {
  const memory = new ConversationEvents('chat', [])
  const scope = { shareId: 's', source: 'window' }
  memory.startShare('s')
  for (const start of [1000, 3000]) {
    const at = start + 2000
    memory.recordView(scope, 'v' + start, { at, frame: { id: 'f' + start },
      video: { start, end: at, segments: 1, frames: 8 } }, at + 20, { fact: '회의 진행' })
  }
  const span = { start: 1700, end: 2700, source: 'audio-observation', complete: true }
  const target = memory.audioTarget('s', span)
  assert.equal(target.id, 'v1000')
  memory.recordAudio(scope, 'a', span, 6000, { heard: '짧은 소리', audioHypothesis: '벨일 수 있음',
    audioRelation: 'related' }, target)
  assert.equal(memory.situation(scope, 5050).speech.length, 0)
  const snapshot = memory.situation(scope, 6100)
  assert.equal(snapshot.views.at(-1).at, 5000)
  assert.equal(snapshot.speech[0].hypothesis, '벨일 수 있음')
  assert.match(memory.readSource('v1000').text, /보조 청취 추측/)
})
