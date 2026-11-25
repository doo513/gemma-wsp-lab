import assert from 'node:assert/strict'
import test from 'node:test'
import { situationParts } from '../web/conversation-events.mjs'
import { ConversationEvents, continuityContext, eventContext, percentageBounds } from '../web/conversation-events.mjs'

const scope = { shareId: 'share-1', source: '회의' }
const view = (id, at) => ({ at, frame: { id, image: 'data:image/jpeg;base64,AA==', capturedAt: at } })
const visual = { fact: '금요일 출시 일정 제안', topic: '출시 일정', state: 'proposal', importance: 'high' }
const heard = { heard: '금요일로 확정합니다', topic: '출시 일정', state: 'confirmed', audioRelation: 'related' }
const span = (start, end, complete = true) => ({ start, end, complete, source: 'audio-observation' })

function book(invoke = null, previous = []) {
  const memory = new ConversationEvents('chat-1', previous, invoke)
  memory.startShare(scope.shareId)
  return memory
}

test('a sequence quote keeps its original frame and timestamp after reload', () => {
  const memory = book()
  const viewAtEnd = view('final', 5300)
  viewAtEnd.coverage = { frames: [{ frameId: 'quote', at: 3300 }, { frameId: 'final', at: 5300 }], skipped: 2 }
  viewAtEnd.quote = { frameId: 'quote', at: 3300, text: 'TEST ONE VARIABLE' }
  const record = memory.recordView(scope, 'sequence', viewAtEnd, 7000, { ...visual, activity: 'video' })
  const reopened = book(null, [JSON.parse(JSON.stringify(record))])
  const source = reopened.readSource(record.id, [view('final', 5300).frame])
  assert.match(source.text, /TEST ONE VARIABLE/)
  assert.match(source.text, /미첨부 화면 2장/)
  assert.equal(source.image, undefined)
  assert.equal(reopened.readSource(record.id, [view('quote', 3300).frame]).imageAtMs, 3300)
  assert.doesNotMatch(JSON.stringify(reopened.situation(scope, 6500)), /TEST ONE VARIABLE/)
  assert.match(JSON.stringify(reopened.situation(scope, 7000)), /TEST ONE VARIABLE/)
})

test('the answer snapshot freezes independent capture and speech boundaries', () => {
  const memory = book()
  memory.recordView(scope, 'screen', view('frame', 1000), 1500, visual)
  memory.recordAudio(scope, 'speech', { ...span(1400, 1600), text: '시험 전사' }, 1850,
    { ...heard, sentenceStatus: 'partial' }, memory.events.get('screen'))
  memory.recordView(scope, 'later', view('other', 1700), 2300, { ...visual, fact: '늦게 확인한 내용' })
  const snapshot = memory.situation(scope, 2000, [span(1800, 1950), span(1990, 2050)])
  assert.deepEqual([snapshot.latestVisualAt, snapshot.latestAudioEnd], [1000, 1600])
  assert.equal(snapshot.speech[0].transcriptCandidate, '시험 전사')
  assert.equal(snapshot.speech[0].sentenceStatus, 'partial')
  assert.equal(snapshot.pendingAudio.length, 1)
  const formatted = situationParts(snapshot)
  assert.ok(formatted.every(part => part.airi_evidence_window === 'situation'))
  assert.doesNotMatch(JSON.stringify(formatted), /늦게 확인한 내용/)
  assert.equal(memory.situation(scope, 2000, [], false).speech.length, 0)
})

test('a question about the last video excludes the home page and an earlier playback', () => {
  const memory = book()
  for (const [i, activity] of ['video', 'other', 'video', 'video', 'other'].entries()) {
    memory.recordView(scope, 'event-' + i, view('f' + i, 1000 + i), 1100 + i,
      { fact: '내용 ' + i, activity })
  }
  const flow = memory.continuity({ cutoff: 1500, videoOnly: true })
  assert.deepEqual(flow.evidence.map(e => e.id), ['event-2', 'event-3'])
})

test('a completed utterance can revise standalone partial audio without moving its event', () => {
  const memory = book()
  memory.recordAudio(scope, 'a', span(1200, 1600, false), 1800,
    { heard: '금요일로 정했다가', sentenceStatus: 'partial' }, null)
  const updated = memory.recordAudio(scope, 'b', span(1200, 2300), 2600,
    { heard: '월요일로 바꿨다고 설명함', sentenceStatus: 'complete', transcriptCandidate: '월요일로 바꿨습니다' }, null)
  assert.equal(updated.id, 'a')
  assert.equal(updated.revision, 2)
  assert.equal(memory.events.size, 1)
  assert.equal(updated.audio.length, 1)
  assert.equal(updated.audio[0].sentenceStatus, 'complete')
})

test('the screen record is usable immediately and a later related audio result updates the same event', async () => {
  const writes = []
  const memory = book(async (name, args) => writes.push({ name, ...args }))
  const first = memory.recordView(scope, 'vision-1', view('frame-1', 1000), 1060, visual)
  await memory.flush()
  assert.equal(first.revision, 1)
  assert.equal(writes[0].updates[0].audio.length, 0)
  assert.equal(memory.images.get('frame-1').capturedAt, 1000)
  const clip = span(1120, 1600, false)
  const matched = memory.audioTarget(scope.shareId, clip)
  assert.equal(matched.id, 'vision-1')
  const next = memory.recordAudio(scope, 'sound-1', clip, 1810, heard, matched)
  await memory.flush()
  assert.equal(next.id, first.id)
  assert.equal(next.visual.frameId, 'frame-1')
  assert.equal(next.revision, 2)
  assert.deepEqual([next.audio[0].start, next.audio[0].end, next.audio[0].complete], [1120, 1600, false])
  assert.equal(memory.events.size, 1)
  assert.ok(!JSON.stringify(writes).includes('data:image'))
  const prior = memory.search({ text: '출시 일정', cutoff: 1700 })[0]
  assert.equal(prior.audio.length, 0)
  assert.equal(prior.state, 'proposal')
  const finalSpan = span(1120, 2050)
  const final = memory.recordAudio(scope, 'sound-final', finalSpan, 2200, heard, memory.audioTarget(scope.shareId, finalSpan))
  assert.deepEqual(final.audio.map(item => [item.id, item.complete]), [['sound-final', true]])
})

test('stores the observation model suggestion alongside its evidence', () => {
  const memory = book()
  const event = memory.recordView(scope, 'nominated', view('mark', 1000), 6600, {
    ...visual, change: 'minor', commentCandidate: true,
  })
  assert.equal(event.commentCandidate, true)
  assert.equal(memory.readSource(event.id).text.includes('먼저 말할 후보'), true)
  assert.equal(new ConversationEvents('chat-1', [event]).events.get(event.id).commentCandidate, true)
})

test('sound that crosses a cut or has an unclear connection remains searchable on its own', () => {
  const memory = book()
  memory.recordView(scope, 'old', view('frame-1', 2000), 2110, visual)
  memory.cut(scope.shareId, 2600)
  memory.recordView(scope, 'new', view('frame-2', 2700), 2780, { ...visual, fact: '두 번째 장면' })
  const crosses = span(2400, 2850)
  assert.equal(memory.audioTarget(scope.shareId, crosses), null)
  const fromCut = memory.recordAudio(scope, 'sound', crosses, 2900, heard, memory.audioTarget(scope.shareId, crosses))
  assert.equal(fromCut.visual, null)
  const later = span(2800, 2930)
  const candidate = memory.audioTarget(scope.shareId, later)
  assert.equal(candidate.id, 'new')
  const unclear = memory.recordAudio(scope, 'unknown', later, 3000, { ...heard, audioRelation: 'unknown' }, candidate)
  assert.equal(unclear.visual, null)
  assert.equal(memory.events.get('new').audio.length, 0)
})

test('an unchanged capture keeps its confirmed event available for late sound', () => {
  const memory = book()
  const first = view('initial', 1000)
  first.frame.sampleHash = 'steady'
  memory.recordView(scope, 'first', first, 1100, visual)
  const late = span(12_000, 14_000)
  const continuing = view('still-visible', 11_500)
  continuing.frame.sampleHash = 'steady'
  memory.trackVisible(scope.shareId, continuing)
  assert.equal(memory.audioTarget(scope.shareId, late)?.id, 'first')
  memory.cut(scope.shareId, 11_800)
  memory.trackVisible(scope.shareId, { ...continuing, at: 12_400 })
  assert.equal(memory.audioTarget(scope.shareId, late), null)
})

test('new frames that show the same state keep the event identity until a cut', () => {
  const memory = book()
  memory.recordView(scope, 'first', view('original', 1000), 1060, visual)
  const same = memory.recordView(scope, 'repeat', view('later', 7700), 7860, visual)
  assert.equal(same.id, 'first')
  assert.equal(memory.events.size, 1)
  const follows = span(7900, 8100)
  assert.equal(memory.audioTarget(scope.shareId, follows).id, 'first')
  memory.cut(scope.shareId, 8300)
  const different = memory.recordView(scope, 'next', view('next-frame', 8400), 8550, visual)
  assert.equal(different.id, 'next')
})

test('a new decision automatically retrieves its earlier proposal rather than the recent unrelated topics', () => {
  const memory = book()
  memory.recordView(scope, 'proposal', view('frame-archive', 1000), 1100, visual)
  for (let i = 0; i < 10; i++) {
    const at = 2000 + i * 1200
    memory.recordView(scope, 'other-' + i, view('other-frame-' + i, at), at + 100,
      { fact: '점심 메뉴를 이야기함', topic: '식사 메뉴' })
  }
  const next = memory.recordView(scope, 'confirmed', view('frame-new', 30_000), 30_200, {
    fact: '앞서 제안한 일정으로 확정', topic: '출시 일정', state: 'confirmed',
  })
  const prior = memory.search({ current: next, cutoff: 30_200 })
  assert.equal(prior[0].id, 'proposal')
  assert.ok(prior.every(record => record.id !== next.id))
  assert.match(eventContext(next, prior), /금요일 출시 일정 제안/)
  assert.ok(memory.search({ text: '삼엽충', cutoff: 30_200 }).length === 0)
  const corrected = memory.recordView(scope, 'corrected', view('frame-corrected', 31_000), 31_200, {
    fact: '출시를 월요일로 정정', topic: '출시 일정', state: 'correction',
  })
  assert.ok(memory.superseded(next, next.at))
  assert.ok(!memory.superseded(corrected, corrected.at))
})

test('important frames survive the share end and expire with the conversation while text remains', () => {
  const memory = book()
  memory.recordView(scope, 'keep', view('high', 1000), 1010, visual)
  memory.recordView(scope, 'low', view('routine', 2000), 2010, { fact: '같은 화면' })
  memory.endShare(scope.shareId)
  assert.equal(memory.images.has('routine'), false)
  assert.ok(memory.readSource('keep').image)
  assert.equal(memory.audioTarget(scope.shareId, span(1010, 1200)), null)
  const saved = JSON.parse(JSON.stringify([...memory.events.values()]))
  memory.releaseImages()
  assert.equal(memory.images.size, 0)
  assert.match(memory.readSource('keep').text, /금요일/)
  const reopened = book(null, saved)
  assert.equal(reopened.readSource('keep').imageExpired, true)
  assert.equal(reopened.search({ text: '출시', cutoff: 3000 })[0].id, 'keep')
})

test('a progress-range question retrieves earlier content and the observations between its markers', () => {
  const memory = book()
  const record = (id, time, fact, progressPercent) => memory.recordView(scope, id, view(id, time), time + 60,
    { fact, topic: '음악 강의', progressPercent })
  record('not-yet', 500, '수업 안내 화면', 10)
  record('earlier', 1000, '도입부에서 리듬과 박자의 차이를 설명', 32)
  record('between', 3000, '한 마디를 네 박으로 나누는 예시', undefined)
  record('later', 5000, '후렴에서 박자를 바꾸는 예시', 48)
  record('after', 9000, '다른 악보를 설명함', 72)
  record('progress-only', 10_000, '', 76)
  const flow = memory.continuity({ cutoff: 12_000, range: percentageBounds('30퍼센트부터 50%까지 무슨 내용이었어?') })
  assert.deepEqual(percentageBounds('30~50%에서 무슨 내용이었어?'), flow.range)
  assert.equal(percentageBounds('화면에 30%와 50%가 보여?'), null)
  assert.equal(percentageBounds('30~120%'), null)
  assert.deepEqual(flow.evidence.map(event => event.id), ['earlier', 'between', 'later'])
  const context = continuityContext(flow)
  assert.match(context, /30%~50%/)
  assert.ok(context.indexOf('리듬') < context.indexOf('한 마디'))
  assert.ok(context.indexOf('한 마디') < context.indexOf('후렴'))
  assert.doesNotMatch(context, /다른 악보/)
  assert.match(context, /저장된 청취·전사가 없다/)
})

test('progress-only markers do not replace earlier readable facts in a chronological answer', () => {
  const memory = book()
  memory.recordView(scope, 'start', view('frame-start', 1000), 1050, {
    fact: '배경에서 종이의 재질을 비교', topic: '제작',
  })
  for (let i = 1; i <= 30; i++) {
    const at = 2000 + i * 400
    memory.recordView(scope, 'marker-' + i, view('frame-' + i, at), at + 100, {
      fact: '', progressPercent: i, topic: '제작',
    })
  }
  const result = memory.continuity({ cutoff: 16_000 })
  assert.equal(result.observed, 31)
  assert.deepEqual(result.evidence.map(event => event.id), ['start'])
  const missing = memory.continuity({ cutoff: 16_000, range: percentageBounds('80%~85%') })
  assert.equal(missing.observed, 0)
  assert.match(continuityContext(missing), /내용 단서 0건/)
})
