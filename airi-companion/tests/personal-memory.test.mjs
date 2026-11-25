import test from 'node:test'
import assert from 'node:assert/strict'
import {
  activeRules,
  activityGap,
  allowComment,
  applyFeedback,
  applyUserOperations,
  confirmWatch,
  emptyMemory,
  waitingWatches,
  WatchCandidates,
} from '../web/personal-memory.mjs'
import { PersonalCompanion } from '../web/personal-companion.mjs'

const typed = '코딩 중에는 먼저 말하지 마. Atlas.zip 다운로드가 완료되면 한 번 알려줘.'
const context = { sessionId: 'A', shareId: 'S', source: '2/3', messageId: 'm1', typed, now: 1000 }
const ops = [
  {
    kind: 'mute',
    activity: 'coding',
    scope: 'session',
    quote: '코딩 중에는 먼저 말하지 마',
    subject: '집중 중 먼저 말하지 않기',
  },
  {
    kind: 'watch',
    activity: 'any',
    scope: 'session',
    quote: 'Atlas.zip 다운로드가 완료되면 한 번 알려줘',
    subject: 'Atlas.zip 다운로드 완료',
    referent: 'named',
    targetName: 'Atlas.zip',
    expectedOutcome: 'success',
  },
]
const saved = () => {
  const memory = emptyMemory()
  applyUserOperations(memory, ops, context)
  return memory
}

test('one user message can create a durable silence rule and a distinct exception for a specific notification', () => {
  const memory = JSON.parse(JSON.stringify(saved()))
  const rules = activeRules(memory, {}, context)
  assert.equal(allowComment(rules, 'coding'), false)
  assert.equal(allowComment(rules, 'video'), true)
  assert.equal(waitingWatches(memory, context).length, 1)
  assert.equal(waitingWatches(memory, { ...context, shareId: null }).length, 0)
  assert.equal(waitingWatches(memory, { ...context, source: 'other' }).length, 0)
  assert.equal(activeRules(memory, {}, { ...context, sessionId: 'B' }).length, 0)
  assert.equal(applyUserOperations(memory, ops, context), false)
})

test('bounds and source survive restore; expiring exception reveals the permanent rule', () => {
  const m = emptyMemory()
  const add = (op, text, id, time = 1000) =>
    applyUserOperations(m, [{ ...op, quote: text, activity: 'coding' }], {
      ...context,
      typed: text,
      messageId: id,
      now: time,
    })
  add({ kind: 'mute', scope: 'global' }, '앞으로 모든 대화에서 코딩 중 조용히 있어', 'a')
  add({ kind: 'allow', scope: 'today' }, '오늘만 코딩 중 먼저 말해', 'b', 1500)
  assert.equal(allowComment(activeRules(m, {}, context), 'coding'), true)
  const expired = { ...context, now: m.rules[1].until }
  assert.equal(allowComment(activeRules(m, {}, expired), 'coding'), false)
  assert.equal(activeRules(emptyMemory(), { rules: m.rules }, { ...context, sessionId: 'B' }).length, 1)
  add({ kind: 'allow', scope: 'share' }, '이번 공유 중에는 말해', 'c', 1700)
  assert.equal(activeRules(m, {}, { ...expired, shareId: 'next' }).length, 1)
  const revoke = { kind: 'revoke', targetId: 'a-0', quote: '그 지시 취소해' }
  assert.ok(applyUserOperations(m, [revoke], { ...context, typed: '그 지시 취소해', messageId: 'r' }))
  assert.equal(activeRules(m, {}, { ...expired, shareId: null }).length, 0)
})

test('quoting a directive supplies no new rule; a topic ban is checked again against the draft', () => {
  const m = emptyMemory()
  const op = { kind: 'avoid', scope: 'session', quote: '공포 영화 얘기는 그만', subject: '공포 영화' }
  assert.equal(
    applyUserOperations(m, [op], { ...context, typed: '영화에서 “공포 영화 얘기는 그만”이라고 했어' }),
    false,
  )
  assert.ok(applyUserOperations(m, [op], { ...context, typed: op.quote }))
  const rules = activeRules(m, {}, context)
  assert.ok(allowComment(rules, 'video'))
  assert.equal(allowComment(rules, 'video', '공포영화가 시작됐어'), false)
})

test('progress, failed retry, other target and ambiguous interpretations never consume a watch', () => {
  const m = saved()
  const item = { watchId: 'm1-1', proof: { ...context, at: 3000, observedAt: 3000, eventId: 'evt' } }
  for (const verdict of [
    { verdict: 'not_yet', observedTarget: 'Atlas.zip' },
    { verdict: 'uncertain', observedTarget: 'Atlas.zip' },
    { verdict: 'fulfilled', observedTarget: 'Orbit.zip', observedOutcome: 'success' },
    { verdict: 'fulfilled', observedTarget: 'Atlas.zip', observedOutcome: 'failure', requestedOutcome: 'success' },
    { verdict: 'fulfilled', observedTarget: 'Atlas.zip', observedOutcome: 'in_progress', requestedOutcome: 'success' },
  ]) {
    assert.equal(confirmWatch(m, item, { ...verdict, message: '메시지' }, context), false)
    assert.equal(m.watches[0].status, 'waiting')
  }
  const yes = {
    verdict: 'fulfilled',
    observedTarget: 'Atlas.zip',
    observedOutcome: 'success',
    message: 'Atlas.zip이 완료됐어.',
  }
  assert.equal(confirmWatch(m, item, yes, { ...context, shareId: 'different' }), false)
  assert.equal(confirmWatch(m, item, yes, context), true)
  assert.equal(confirmWatch(m, item, yes, context), false)
  assert.equal(m.watches[0].proof.eventId, 'evt')
})

test('watch verification can run during output, but the notice waits for the saved reply', async () => {
  const store = saved()
  let busy = true
  let spareSlot = false
  const presented = []
  const calls = []
  const app = new PersonalCompanion({
    context: () => ({ ...context, now: 99_000 }),
    occupied: () => busy,
    canVerify: () => spareSlot,
    beforeDeliver: async () => { calls.push('previous_reply_saved') },
    issue: (e) => assert.fail(e),
    present: (m) => presented.push(m),
    invoke: async (name, args) => {
      calls.push(name)
      if (name === 'verify_watch_event') {
        assert.equal(args.image, 'the-frozen-frame')
        return { verdict: 'fulfilled', observedTarget: 'Atlas.zip', observedOutcome: 'success', message: '완료됐어.' }
      }
      if (name === 'session_personal_memory') return structuredClone(store)
      if (name === 'save_personal_memory') {
        Object.assign(store, structuredClone(args.memory))
        store.revision++
        return structuredClone(store)
      }
      if (name === 'deliver_session_notice') {
        store.watches[0].status = 'delivered'
        store.revision++
        return { memory: structuredClone(store), message: { id: 'notice:m1-1' } }
      }
      throw Error(name)
    },
  })
  app.sessionId = 'A'
  app.memory = structuredClone(store)
  app.resetShare()
  app.observe(
    { activity: 'coding', change: 'alert', matches: ['0'] },
    app.watching,
    { ...context, at: 3000, frameId: 'f1' },
    'the-frozen-frame',
  )
  clearTimeout(app.timer)
  app.timer = null
  await app.drain()
  assert.deepEqual(calls, [])
  spareSlot = true
  clearTimeout(app.timer)
  app.timer = null
  await app.drain()
  assert.equal(store.watches[0].status, 'confirmed')
  assert.deepEqual(presented, [])
  busy = false
  clearTimeout(app.timer)
  app.timer = null
  await app.drain()
  assert.equal(presented.length, 1)
  assert.deepEqual(calls.slice(-2), ['previous_reply_saved', 'deliver_session_notice'])
  const candidates = new WatchCandidates()
  for (let i = 0; i < 12; i++) candidates.offer('w', { shareId: 'S', frameId: 'f' + i }, 'img')
  assert.equal(candidates.items.length, 4)
  assert.equal(candidates.items.at(-1).proof.frameId, 'f11')
})

test('explicit feedback outweighs an unanswered comment and changes only the matching activity', () => {
  const m = emptyMemory()
  applyFeedback(m, 'coding', 1)
  const weak = activityGap(m, {}, 'coding')
  applyFeedback(m, 'coding', 4)
  assert.ok(activityGap(m, {}, 'coding') > weak)
  assert.equal(activityGap(m, {}, 'video'), 1)
  assert.equal(activityGap(emptyMemory(), { feedback: m.feedback }, 'coding'), activityGap(m, {}, 'coding'))
})

test('an exhausted JSON retry leaves the watch waiting for a new sample', async () => {
  const memory = saved()
  const calls = []
  const issues = []
  const app = new PersonalCompanion({
    context: () => context,
    occupied: () => false,
    issue: (message) => issues.push(message),
    present: () => assert.fail('An invalid decision must never be presented'),
    invoke: async (name) => {
      calls.push(name)
      if (name === 'verify_watch_event') return { verdict: 'uncertain', outputIssue: '잘린 모델 응답' }
      throw Error(name)
    },
  })
  app.sessionId = 'A'
  app.memory = memory
  app.resetShare()
  app.candidates.offer('m1-1', { ...context, at: 2400, frameId: 'f1' }, 'frozen-frame')
  await app.drain()
  await app.drain()
  assert.deepEqual(calls, ['verify_watch_event'])
  assert.equal(memory.watches[0].status, 'waiting')
  assert.equal(app.candidates.items.length, 0)
  assert.equal(issues.length, 1)
})

test('a nominated transient frame is verified ahead of routine samples under memory pressure', () => {
  const queue = new WatchCandidates(12)
  queue.offer('w', {shareId:'S',frameId:'match'}, 'img', 'match', null, true)
  for (let i=0;i<10;i++) queue.offer('w', {shareId:'S',frameId:'f'+i}, 'img')
  assert.equal(queue.next().proof.frameId, 'match')
  assert.ok(queue.dropped > 0)
  assert.ok(queue.items.reduce((n,item)=>n+item.image.length,0) <= 12)
})

test('cancelling while a matching event is under review prevents a late confirmation and delivery', () => {
  const memory = saved()
  const quote = '맡긴 알림 취소해'
  const cancelled = applyUserOperations(memory, [{ kind: 'revoke', targetId: 'm1-1', quote }], {
    ...context, typed: quote, messageId: 'cancel', now: 4100,
  })
  assert.ok(cancelled)
  const restored = JSON.parse(JSON.stringify(memory))
  assert.equal(restored.watches[0].status, 'cancelled')
  assert.equal(waitingWatches(restored, context).length, 0)
  const late = { watchId: 'm1-1', proof: { ...context, at: 3900 } }
  const verdict = { verdict: 'fulfilled', observedTarget: 'Atlas.zip', message: '완료됐어.' }
  assert.equal(confirmWatch(restored, late, verdict, context), false)
})

test('an ambiguous pointing request waits for the user; another target can never complete the clarified watch', () => {
  const m = emptyMemory()
  const quote = '이 파일이 끝나면 알려줘'
  applyUserOperations(m, [{ kind: 'watch', quote, subject: quote, referent: 'pointing' }], {
    ...context,
    typed: quote,
  })
  assert.equal(m.watches[0].status, 'needs_target')
  assert.equal(waitingWatches(m, context).length, 0)
  const clarification = 'ATLAS.zip 파일이야'
  applyUserOperations(
    m,
    [{ kind: 'clarify', targetId: 'm1-0', quote: clarification, targetName: 'ATLAS.zip' }],
    { ...context, messageId: 'm2', typed: clarification, now: 2000 },
  )
  const item = { watchId: 'm1-0', proof: { ...context, at: 3000, eventId: 'event' } }
  const verdict = {
    verdict: 'fulfilled',
    observedTarget: 'ORBIT.zip',
    message: '완료됐습니다.',
  }
  assert.equal(confirmWatch(m, item, verdict, context), false)
  assert.equal(confirmWatch(m, item, { ...verdict, observedTarget: 'ATLAS.zip' }, context), true)
})
