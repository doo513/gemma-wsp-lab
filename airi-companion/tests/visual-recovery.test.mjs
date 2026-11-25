import assert from 'node:assert/strict'
import test from 'node:test'
import { RECOVERY_WINDOW_MS, VisualRecovery } from '../web/visual-recovery.mjs'
import { WorkingMemory } from '../web/proactive-agent.mjs'

const view = (id, sampleHash, at, source = 'test window') => ({
  frame: { id, sampleHash }, at, scope: { shareId: 'share', source },
})

test('a short local change stays available after the background returns', () => {
  const recovery = new VisualRecovery(() => assert.fail('unexpected gap'))
  const before = view('first', 'steady', 1000)
  const transient = view('brief', 'popup', 1700)
  const after = view('latest', 'steady', 2500)
  recovery.capture(before, false)
  recovery.capture(transient, false)
  assert.equal(recovery.next(), undefined)
  recovery.capture(after, false)
  const saved = recovery.next(after.frame.id)
  assert.equal(saved.frame, transient.frame)
  assert.equal(saved.reference, before)
  assert.equal(recovery.continuityStart(after.at), transient.at)
  recovery.finish(recovery.begin(saved))
  assert.equal(recovery.next(), undefined)
})

test('a failed frame gets one retry, then releases its slot and marks its time', () => {
  const gaps = []
  const recovery = new VisualRecovery(at => gaps.push(at))
  const first = view('failed', 'x', 1000)
  const retry = recovery.retry(recovery.begin(first), 1500)
  assert.equal(retry, true)
  assert.equal(recovery.next(first.frame.id), undefined)
  assert.equal(recovery.retry(recovery.begin(recovery.next()), 2100), false)
  assert.equal(recovery.next(), undefined)
  assert.deepEqual(gaps, [1000])
  assert.equal(recovery.activeId, null)
  assert.equal(recovery.continuityStart(2500), 1000)
  const available = view('new', 'new', 2200)
  recovery.capture(available, true)
  assert.equal(recovery.next().frame, available.frame)
})

test('expired or excess candidates record gaps and release their images', () => {
  const gaps = []
  const recovery = new VisualRecovery(at => gaps.push(at))
  for (let i = 1; i <= 4; i++) recovery.capture(view('cut-' + i, 'hash-' + i, i * 1000), true)
  assert.equal(recovery.pending.size, 3)
  assert.deepEqual(gaps, [1000])
  recovery.prune(4001 + RECOVERY_WINDOW_MS)
  assert.equal(recovery.pending.size, 0)
  assert.deepEqual(gaps, [1000, 2000, 3000, 4000])
  recovery.close()
  assert.equal(recovery.recent.length, 0)
})

test('a late recovery is inserted by capture time and keeps the present scene current', () => {
  const memory = new WorkingMemory()
  memory.record(3000, '현재 화면')
  memory.record(1000, '뒤늦게 읽은 이전 화면')
  assert.equal(memory.latest(), '현재 화면')
  assert.match(memory.formatForPrompt(2000), /뒤늦게 읽은 이전 화면/)
  assert.doesNotMatch(memory.formatForPrompt(2000), /현재 화면/)
})
