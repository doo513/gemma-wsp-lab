import assert from 'node:assert/strict'
import test from 'node:test'
import { SceneTimeline, fitScreenRequest, formatScreenContext } from '../web/scene-timeline.mjs'
import { InitiativePolicy, WorkingMemory, isBoilerplateFiller } from '../web/initiative.mjs'

const frame = (capturedAt, image, changedPixels = 0.5) => ({ id:String(capturedAt), capturedAt, image, changedPixels })

test('a reply freezes its evidence and a later question can recover a transient dialog', () => {
  const book = new SceneTimeline()
  const normal = frame(9900,'slide')
  book.frame(null,normal)
  book.split(10000)
  const frozen = book.context(10000)
  const warning = frame(11000,'warning')
  book.split(11000)
  book.frame(normal,warning)
  book.split(13000)
  book.frame(warning,frame(13000,'slide'))
  assert.deepEqual(book.context(10000),frozen)
  assert.equal(book.pendingFrame(13100,'slide').image,'warning')
  assert.equal(book.next(13100).start,6000)
  const row = book.rows.find(r => r.start===11000)
  const revision = row.revision
  book.observe(11900,'lines',{source:'transcript',end:11900,text:'파일을 찾을 수 없습니다'})
  assert.equal(book.commit(row,revision,'incomplete'),false)
  assert.ok(book.commit(row,row.revision,'경고창이 나타남'))
  assert.equal(book.context(15000,'경고창').related[0].note,'경고창이 나타남')
  assert.ok(!book.document().includes('data:image'))
  book.observe(11800,'lines',{source:'transcript',end:11800,text:'확인'})
  assert.equal(row.pending,true)
  assert.equal(row.frames.length,0)
})

test('overload marks gaps and preserves bounded pending images', () => {
  const book = new SceneTimeline()
  for(let i=0;i<50;i++) book.frame(null,frame(i*6000,'img'+i))
  assert.equal(book.rows.filter(r=>r.pending).length,18)
  assert.ok(book.dropped>0)
  assert.ok(book.context(300000).gaps.length)
})

test('bounded request preserves the question, timestamp and image ahead of history', () => {
  const current={role:'user',content:[{type:'text',text:'질문'},{type:'text',text:'Captured screen frame at 10.'},{type:'image_url',image_url:{url:'data:image/png;base64,AAA'}},{type:'text',text:'x'.repeat(1600)}]}
  const result=fitScreenRequest([{role:'user',content:'y'.repeat(4000)},current],900)
  assert.equal(result.length,1)
  assert.deepEqual(result[0].content,current.content.slice(0,3))
})

test('formatScreenContext deduplicates recent and related scene notes into AIRI flat bullets', () => {
  const shared = { at: 6000, until: 11000, note: '경고창이 나타남', dialogue: [{ source: 'transcript', start: 6500, end: 6800, text: '파일 오류' }], incomplete: false }
  const block = formatScreenContext({
    observations: [{ capturedAt: 11000, scene: 'document', activity: 'transition', needsAnalysis: true, confidence: 0.9 }],
    memory: { recent: [shared], related: [shared], omitted: 1 },
    sounds: [{ at: 11000, labels: ['Bell'] }],
    pendingAudio: true,
  })
  assert.ok(block.startsWith('[Context]\n- verify-rule:'))
  assert.equal(block.split('경고창이 나타남').length - 1, 1)
  assert.ok(block.includes('- app-sound'))
  assert.ok(block.includes('- audio-pending:'))
})

test('InitiativePolicy expires fulfilled watch requests to prevent zombie notification loops', () => {
  const policy = new InitiativePolicy(1000, 0)
  const messages = [
    { role: 'user', content: '질의응답 시작하면 알려줘.' },
  ]
  assert.equal(policy.activeConversation(messages, 0).length, 1)
  assert.ok(policy.accept('질의응답이 시작됐어요.', 10000, messages.length + 1))
  messages.push({ role: 'assistant', content: '질의응답이 시작됐어요.' })
  assert.equal(policy.activeConversation(messages, 0).length, 0)
  messages.push({ role: 'user', content: '다음 화면 전환되면 또 알려줘.' })
  const active = policy.activeConversation(messages, 0)
  assert.equal(active.length, 1)
  assert.equal(active[0].text, '다음 화면 전환되면 또 알려줘.')
})

test('InitiativePolicy supports timed live briefing and triggers on consecutive pixel changes in watch mode', () => {
  const policy = new InitiativePolicy(1000, 0, { mode: 'briefing', goal: '20초 브리핑', durationSec: 20 })
  assert.equal(policy.mode, 'briefing')
  assert.equal(policy.candidate(4000, { frame: { id: 'f1', capturedAt: 4000, changedPixels: 0.1 } }), true)
  assert.equal(policy.accept('첫 번째 실시간 브리핑입니다.', 4200, 1), true)
  assert.equal(policy.candidate(8500, { frame: { id: 'f2', capturedAt: 8500, changedPixels: 0.12 } }), true)
  // Expire after 20s window (1000 + 20000 = 21000)
  assert.equal(policy.candidate(21500, { frame: { id: 'f3', capturedAt: 21500, changedPixels: 0.2 } }), false)
  assert.equal(policy.mode, 'watch')
  assert.equal(policy.briefingCompleted, true)

  // In watch mode, consecutive visual changes with different frame IDs must not be blocked as duplicates
  assert.equal(policy.candidate(37000, { frame: { id: 'f4', capturedAt: 37000, changedPixels: 0.15 } }), true)
  assert.equal(policy.accept('화면에 새로운 경고창이 나타났어요.', 37500, 2), true)
  assert.equal(policy.candidate(53000, { frame: { id: 'f5', capturedAt: 53000, changedPixels: 0.18 } }), true)

  // Newly transcribed speech bypasses visual cooldown even when screen pixels are unchanged
  assert.equal(
    policy.candidate(42000, {
      frame: { id: 'f4', capturedAt: 37000, changedPixels: 0.0 },
      newSpeech: [{ language: 'ko', text: '오늘 발표의 핵심은 실시간 음성 인식입니다.' }],
    }),
    true
  )
})

test('InitiativePolicy prioritizes fresh live native audio clips and drops stale or duplicate clips', () => {
  const policy = new InitiativePolicy(1000, 0, { mode: 'watch' })
  // Fresh live audio clip bypasses default 8s visual warmup immediately
  assert.equal(
    policy.candidate(3500, {
      frame: { id: 'f1', capturedAt: 3400, changedPixels: 0.0 },
      liveAudio: { seq: 1, startMs: 1200, endMs: 3200, durationMs: 2000, wavBase64: 'AAA' },
    }),
    true
  )
  assert.equal(policy.accept('방금 들린 말과 현재 화면을 함께 확인했어요.', 4500, 1), true)
  // Duplicate seq must not re-trigger
  assert.equal(
    policy.candidate(8000, {
      frame: { id: 'f1', capturedAt: 7900, changedPixels: 0.0 },
      liveAudio: { seq: 1, startMs: 1200, endMs: 3200, durationMs: 2000, wavBase64: 'AAA' },
    }),
    false
  )
  // Stale clip (>8s old) must not trigger
  assert.equal(
    policy.candidate(12000, {
      frame: { id: 'f1', capturedAt: 11900, changedPixels: 0.0 },
      liveAudio: { seq: 2, startMs: 1000, endMs: 3500, durationMs: 2500, wavBase64: 'BBB' },
    }),
    false
  )
  // Next fresh clip after comment cooldown triggers right away
  assert.equal(
    policy.candidate(12000, {
      frame: { id: 'f2', capturedAt: 11900, changedPixels: 0.0 },
      liveAudio: { seq: 3, startMs: 9000, endMs: 11800, durationMs: 2800, wavBase64: 'CCC' },
    }),
    true
  )
})

test('fitScreenRequest preserves input_audio alongside image_url', () => {
  const current = {
    role: 'user',
    content: [
      { type: 'text', text: '방금 뭐라고 했어?' },
      { type: 'input_audio', input_audio: { data: 'UklGRg==', format: 'wav' } },
      { type: 'text', text: 'Captured screen frame at 10.' },
      { type: 'image_url', image_url: { url: 'data:image/png;base64,AAA' } },
      { type: 'text', text: 'x'.repeat(2000) },
    ],
  }
  const result = fitScreenRequest([{ role: 'user', content: 'y'.repeat(4000) }, current], 1200)
  assert.equal(result.length, 1)
  assert.ok(result[0].content.some(p => p.type === 'input_audio'))
  assert.ok(result[0].content.some(p => p.type === 'image_url'))
  assert.equal(result[0].content.length, 4)
})

test('InitiativePolicy blocks near-duplicate paraphrases and stays quiet on static briefing frames', () => {
  const policy = new InitiativePolicy(1000, 0, { mode: 'briefing', goal: '유튜브 브리핑' })
  // First briefing fires even if frame is static
  assert.equal(policy.candidate(4000, { frame: { id: 'f1', capturedAt: 3900, changedPixels: 0.0 } }), true)
  assert.equal(
    policy.accept("유튜브에서 '타이그리스가 폭화해도 함박인 이유'라는 제목의 영상을 보고 있으며, 영상 썸네일에는 타이그리스 캐릭터 이미지가 보입니다.", 4200, 1),
    true
  )
  // Near-duplicate paraphrase (only one word changed) must be rejected
  assert.equal(
    policy.accept("현재 유튜브에서 '타이그리스가 폭화해도 함박인 이유'라는 제목의 영상을 시청 중이며, 영상 썸네일에는 타이그리스 캐릭터 이미지가 화면에 보입니다.", 8500, 2),
    false
  )
  // Static frame (< 3% pixel change) with no new audio stays silent in briefing mode
  assert.equal(policy.candidate(9000, { frame: { id: 'f2', capturedAt: 8900, changedPixels: 0.01 } }), false)
  // Active live audio keeps briefing alive even on small visual motion
  assert.equal(policy.candidate(11000, { frame: { id: 'f2', capturedAt: 10900, changedPixels: 0.01 }, audioActive: true }), true)
  policy.skip(11200)
  // Genuine scene change (>= 3% change) triggers and distinct comment is accepted
  assert.equal(policy.candidate(15000, { frame: { id: 'f3', capturedAt: 14900, changedPixels: 0.14 } }), true)
  assert.equal(policy.accept('스파이더맨이 뉴욕까지 태워달라고 부탁하는 장면으로 바뀌었네요.', 15500, 2), true)
})

test('WorkingMemory bounds context to 5 entries and applyOutcome filters boilerplate while keeping memos', () => {
  const wm = new WorkingMemory(5)
  for (let i = 1; i <= 7; i++) {
    wm.record(i * 1000, `장면 ${i}: 고유 사건 발생 ${i * 17}`)
  }
  assert.equal(wm.entries.length, 5)
  assert.ok(wm.latest().includes('장면 7'))

  assert.equal(isBoilerplateFiller('와, 이 캐릭터 표정이 정말 강렬하네요!'), true)
  assert.equal(isBoilerplateFiller('잔잔한 음악이 분위기를 잡아주네요.'), true)
  assert.equal(isBoilerplateFiller('어, 시바가 방금 박치기로 선공하면서 전세가 뒤집혔네!'), false)

  const policy = new InitiativePolicy(1000, 0, { mode: 'watch' })
  // Low score stays silent, but memo is still recorded into WorkingMemory
  assert.equal(
    policy.applyOutcome({ memo: '소년이 7살에 힘이 강해짐', score: 4, speak: false, message: '' }, 5000, 1),
    null
  )
  assert.equal(policy.memory.latest(), '소년이 7살에 힘이 강해짐')
  assert.equal(policy.lastObservedAt, 5000)

  // Boilerplate exclamation with score 7 is blocked, memo still kept
  assert.equal(
    policy.applyOutcome({ memo: '전투 직전 대치 중', score: 7, speak: true, message: '와, 이 캐릭터 표정이 정말 강렬하네요!' }, 9000, 1),
    null
  )
  assert.equal(policy.memory.entries.length, 2)

  // Concrete contextual turn with score 8 speaks cleanly
  const spoken = policy.applyOutcome(
    { memo: '시바가 갑자기 박치기로 선공함', score: 8, speak: true, message: '어, 아까 대치하던 시바가 갑자기 박치기로 선공하네!' },
    14000,
    2
  )
  assert.equal(spoken, '어, 아까 대치하던 시바가 갑자기 박치기로 선공하네!')

  // Silent digest fires during busy/speaking states after 3.8s gap
  assert.equal(policy.silentCandidate(16000, { frame: { capturedAt: 15900, changedPixels: 0.1 }, audioActive: true }), false)
  assert.equal(policy.silentCandidate(18500, { frame: { capturedAt: 18400, changedPixels: 0.1 }, audioActive: true }), true)
})

test('Vision-Immediate scene switch bypasses long cooldown, cuts old audio, and expires answered chat turns', () => {
  const policy = new InitiativePolicy(1000, 0, { mode: 'watch' })
  assert.equal(policy.accept('첫 번째 릴스 내용 반응입니다.', 5000, 1), true)
  // Normally locked out until 5000 + 9500 = 14500
  assert.equal(policy.candidate(8000, { frame: { id: 'f2', capturedAt: 7900, changedPixels: 0.08 } }), false)

  // User swipes to a new Reel at t=8200 -> notifySceneSwitch unlocks after 450ms settle
  policy.notifySceneSwitch(8200)
  // Audio clip from BEFORE the swipe (startMs=5500, endMs=8100) must be ignored
  assert.equal(
    policy.candidate(8500, {
      frame: { id: 'f3', capturedAt: 8400, changedPixels: 0.4 },
      liveAudio: { seq: 1, startMs: 5500, endMs: 8100, durationMs: 2600, wavBase64: 'OLD' },
    }),
    false
  )
  // After 450ms settle (8200 + 450 = 8650), Vision-Immediate fires immediately without waiting for audio!
  assert.equal(policy.candidate(8700, { frame: { id: 'f4', capturedAt: 8650, changedPixels: 0.4 } }), true)
  assert.equal(policy.lastTrigger, 'scene-switch')

  // Answered ordinary chat turn must not reappear in activeConversation
  const messages = [
    { role: 'user', content: '지금 유튜브 내용 검색해봐' },
    { role: 'assistant', content: '검색 결과를 알려드렸어요.' },
  ]
  policy.markChatAnswered(messages.length)
  assert.equal(policy.activeConversation(messages, 0).length, 0)
})
