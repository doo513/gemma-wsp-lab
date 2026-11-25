import assert from 'node:assert/strict'
import test from 'node:test'
import { SessionRecord, attachRecordedMemory, scopeArchiveQuestion } from '../web/session-record.mjs'
import { SceneTimeline, formatScreenContext } from '../web/scene-timeline.mjs'
import { WorkingMemory } from '../web/proactive-agent.mjs'

test('the text export waits for audio shutdown before sealing', async () => {
  const calls = []
  let stopAudio
  const record = new SessionRecord((name, args) => {
    calls.push([name, args])
    return Promise.resolve()
  }, { session: 'share', source: 'fixture', startedAt: 1000 })
  const finishing = record.finish({ stoppedAt: 1120, scenes: [] }, new Promise(resolve => { stopAudio = resolve }))
  await new Promise(resolve => setImmediate(resolve))
  assert.deepEqual(calls.map(([name]) => name), ['start_session_record'])
  stopAudio()
  await finishing
  assert.equal(calls.at(-1)[0], 'finish_session_record')
})

test('live commits preserve origin, original time and receipt time in a frozen question', () => {
  const book = new SceneTimeline()
  const shot = { id: 'a', image: 'frame-a', capturedAt: 1000, changedPixels: 0.5 }
  book.frame(null, shot)
  book.recordView({ frame: shot, at: 1000 }, '63718', { id: 'view', committedAt: 1100 })
  const frozen = book.context(1200, '화면')
  book.recordHeard({ startMs: 1400, endMs: 1800 }, '확정이라는 말처럼 들림', { id: 'sound', committedAt: 2100 })
  book.observe(1900, 'lines', { start: 1500, end: 1900, source: 'subtitle', text: '아직 확정되지 않았습니다' })
  assert.equal(frozen.recent[0].dialogue.length, 0)
  assert.equal(frozen.recent[0].observations[0].committedAt, 1100)
  assert.equal(book.observedFrame(1050, [shot], ''), undefined)
  assert.equal(book.observedFrame(1200, [shot], ''), shot)
  const context = formatScreenContext({ memory: book.context(2500) })
  assert.match(context, /audio-observation/)
  assert.match(context, /subtitle/)
  assert.match(context, /frameId":"a"/)
})

test('a new numeric reading stays distinct even when the surrounding scene wording is unchanged', () => {
  const memory = new WorkingMemory()
  memory.record(1000, { fact: '공유 화면에서 31079 숫자가 표시되고 있습니다.' })
  memory.record(1400, { fact: '공유 화면에서 86142 숫자가 표시되고 있습니다.' })
  assert.match(memory.latest(), /86142/)
  assert.match(memory.formatForPrompt(1200), /31079/)
  assert.doesNotMatch(memory.formatForPrompt(1200), /86142/)
})

test('the previous reply interval excludes its input image and later commits', () => {
  const book = new SceneTimeline()
  const items = [
    ['frozen', 1100, 1250],
    ['during', 1400, 1700],
    ['read-after-reply', 1800, 2300],
    ['after-reply', 2300, 2600],
  ]
  for (const [frameId, at, committedAt] of items) {
    book.recordView({ at, frame: { id: frameId } }, frameId, { id: frameId, committedAt })
  }
  const observations = book.observationsDuring({ from: 1000, until: 2100, frameId: 'frozen' })
  assert.deepEqual(observations.map(item => item.frameId), ['during'])
  const afterRecovery = book.observationsDuring({ from: 1000, until: 2100, frameId: 'frozen' }, 2500)
  assert.deepEqual(afterRecovery.map(item => item.frameId), ['during', 'read-after-reply'])
})

test('archived memory keeps an image time separate from an audio candidate', () => {
  const messages = [{ role: 'user', content: '첫 부분' }]
  attachRecordedMemory(messages, [{
    id: 'session-1', source: 'lecture', at: '00:00:05.200', imageAt: '00:00:06.100',
    text: 'Whisper 자동 전사 후보', image: 'fixture-jpeg',
  }])
  assert.match(messages[0].content[1].text, /00:00:05.200/)
  assert.match(messages[0].content[2].text, /00:00:06.100/)
  assert.equal(messages[0].content[3].image_url.url, 'fixture-jpeg')
})

test('an explicit archived question uses the saved image, with an opt-in comparison to the live sample', () => {
  const messages=()=>[{role:'user',content:[
    {type:'text',text:'어제 기록의 색이 뭐야?'},
    {type:'image_url',image_url:{url:'later-window'},airi_evidence_window:'current_view'},
    {type:'image_url',image_url:{url:'attachment'},airi_evidence_window:'user_attachment'}]}]
  const archived=[{id:'record',at:'00:10',sourceKind:'correction',text:'비취색',image:'past-frame'}]
  for (const compare of [false,true]) {
    const turns=messages()
    scopeArchiveQuestion(turns,compare)
    attachRecordedMemory(turns,archived,true)
    const images=turns[0].content.filter(p=>p.type==='image_url').map(p=>p.image_url.url)
    assert.deepEqual(images,compare?['later-window','attachment','past-frame']:['attachment','past-frame'])
  }
})
