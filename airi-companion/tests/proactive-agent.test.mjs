import assert from 'node:assert/strict'
import test from 'node:test'
import {
  AgentMind,
  AmbientContextBus,
  DesktopFocusGate,
  ProactiveDirector,
  WorkingMemory,
  isAwkwardAiFiller,
  topicOverlap,
} from '../web/proactive-agent.mjs'

test('Zero-Timer Proactivity: elapsed time alone never fires any spark', () => {
  const director = new ProactiveDirector(1_000)
  // Baseline window
  const s0 = director.onDesktopSnapshot({
    appName: 'Code.exe',
    title: 'app.js - Visual Studio Code',
    isSelf: false,
    private: false,
    idleMs: 200,
    capturedAt: 1_000,
  })
  assert.deepEqual(s0, [])

  // 15 minutes pass on the exact same window with active user — 0 sparks!
  for (let t = 60_000; t <= 900_000; t += 60_000) {
    const sparks = director.onDesktopSnapshot({
      appName: 'Code.exe',
      title: 'app.js - Visual Studio Code',
      isSelf: false,
      private: false,
      idleMs: 1_000,
      capturedAt: t,
    })
    assert.deepEqual(sparks, [])
  }
})

test('DesktopFocusGate (AIRI VideoNotifyGate pattern): enforces 3s dwell, deduplicates keys, and masks private windows', () => {
  const gate = new DesktopFocusGate({ dwellMs: 3000 })

  // Startup baseline never sparks
  assert.deepEqual(
    gate.observe({ appName: 'Code.exe', title: 'main.rs - VS Code', isSelf: false, private: false, idleMs: 0, capturedAt: 1000 }).sparks,
    [],
  )

  // Brief Alt-Tab / fast Shorts scroll (< 3s) does NOT spark
  assert.deepEqual(
    gate.observe({ appName: 'chrome.exe', title: 'Short 1 - YouTube', isSelf: false, private: false, idleMs: 0, capturedAt: 2000 }).sparks,
    [],
  )
  assert.deepEqual(
    gate.observe({ appName: 'chrome.exe', title: 'Short 2 - YouTube', isSelf: false, private: false, idleMs: 0, capturedAt: 3500 }).sparks,
    [],
  )

  // User stays >= 3s on Short 2 -> settles and emits exactly 1 spark:context_shift
  assert.deepEqual(
    gate.observe({ appName: 'chrome.exe', title: '(2) Short 2 - YouTube', isSelf: false, private: false, idleMs: 0, capturedAt: 5000 }).sparks,
    [],
  )
  const settled = gate.observe({ appName: 'chrome.exe', title: 'Short 2 - YouTube', isSelf: false, private: false, idleMs: 0, capturedAt: 6600 })
  assert.equal(settled.sparks.length, 1)
  assert.equal(settled.sparks[0].type, 'spark:context_shift')
  assert.equal(settled.sparks[0].payload.title, 'Short 2')

  // Private window resets pending and never emits spark
  const priv = gate.observe({ appName: '', title: '', isSelf: false, private: true, idleMs: 0, capturedAt: 8000 })
  assert.deepEqual(priv.sparks, [])

  // Switching back to already-notified Short 2 does NOT re-spark
  assert.deepEqual(
    gate.observe({ appName: 'Code.exe', title: 'main.rs - VS Code', isSelf: false, private: false, idleMs: 0, capturedAt: 9000 }).sparks,
    [],
  )
  assert.deepEqual(
    gate.observe({ appName: 'Code.exe', title: 'main.rs - VS Code', isSelf: false, private: false, idleMs: 0, capturedAt: 13000 }).sparks,
    [],
  )
  assert.deepEqual(
    gate.observe({ appName: 'chrome.exe', title: 'Short 2 - YouTube', isSelf: false, private: false, idleMs: 0, capturedAt: 15000 }).sparks,
    [],
  )
  assert.deepEqual(
    gate.observe({ appName: 'chrome.exe', title: 'Short 2 - YouTube', isSelf: false, private: false, idleMs: 0, capturedAt: 19000 }).sparks,
    [],
  )
})

test('DesktopFocusGate emits spark:user_return exactly once on idle -> active transition', () => {
  const gate = new DesktopFocusGate({ returnIdleMs: 300_000 })
  gate.observe({ appName: 'chrome.exe', title: '뉴스', isSelf: false, private: false, idleMs: 0, capturedAt: 1000 })

  // Sitting idle for 6 minutes never sparks
  assert.deepEqual(
    gate.observe({ appName: 'chrome.exe', title: '뉴스', isSelf: false, private: false, idleMs: 360_000, capturedAt: 361_000 }).sparks,
    [],
  )
  assert.deepEqual(
    gate.observe({ appName: 'chrome.exe', title: '뉴스', isSelf: false, private: false, idleMs: 420_000, capturedAt: 421_000 }).sparks,
    [],
  )

  // User moves mouse/types -> emits spark:user_return once
  const returned = gate.observe({ appName: 'chrome.exe', title: '뉴스', isSelf: false, private: false, idleMs: 400, capturedAt: 425_000 })
  assert.equal(returned.sparks.length, 1)
  assert.equal(returned.sparks[0].type, 'spark:user_return')

  // Subsequent active polls do NOT repeat spark:user_return
  assert.deepEqual(
    gate.observe({ appName: 'chrome.exe', title: '뉴스', isSelf: false, private: false, idleMs: 500, capturedAt: 427_000 }).sparks,
    [],
  )
})

test('Beyond AIRI AgentMind: hold_thought & followup intentions match later events and expire cleanly', () => {
  const director = new ProactiveDirector(1000)

  // Agent chooses hold_thought on an early drama scene
  const held = director.applySparkDecision(
    { action: 'hold_thought', reason: '아직 초반', thought: '언쟁 결론 나면 한마디', watchFor: '교장 언쟁 결론', message: '' },
    { type: 'spark:sensory_salience', at: 5000 },
    5000,
    { sharing: true },
  )
  assert.equal(held.action, 'hold_thought')
  assert.equal(held.spoken, null)
  assert.equal(director.mind.intentions.length, 1)

  // Unrelated minor perception does NOT trigger the intention or any spark
  const quiet = director.onSensoryPerception(
    { fact: '복도를 걷는 학생들', heard: '', change: 'minor', topic: '복도 이동' },
    12_000,
  )
  assert.equal(quiet, null)
  assert.equal(director.mind.intentions.length, 1)

  // Matching perception triggers spark:intention_matched and consumes intention (one-shot)
  const matched = director.onSensoryPerception(
    { fact: '교장 선생님이 책상을 치며 언쟁 결론을 내림', heard: '당장 중단해!', change: 'minor', topic: '교장 지시' },
    18_000,
  )
  assert.ok(matched)
  assert.equal(matched.type, 'spark:intention_matched')
  assert.equal(director.mind.intentions.length, 0)

  // TTL expiration removes stale intentions
  const mind = new AgentMind(2)
  mind.add({ kind: 'wait_return', thought: '빌드 확인', watchFor: '복귀', now: 1000, ttlMs: 5000 })
  assert.equal(mind.matchEvent({ eventKind: 'user_return', now: 7000 }), null)
  assert.equal(mind.intentions.length, 0)
})

test('2-Stage Perception Separation: same/minor update WorkingMemory silently; turning_point/alert emit spark', () => {
  const director = new ProactiveDirector(1000)

  assert.equal(
    director.onSensoryPerception({ fact: '교실 수업 중', heard: '칠판 봐라', change: 'same', topic: '교실 수업' }, 5000),
    null,
  )
  assert.equal(
    director.onSensoryPerception({ fact: '학생이 질문함', heard: '이거 무슨 뜻이에요?', change: 'minor', topic: '교실 수업' }, 10_000),
    null,
  )
  assert.equal(director.memory.entries.length, 2)

  const spark = director.onSensoryPerception(
    { fact: '갑자기 경보음이 울리며 정전됨', heard: '비상 대피 방송', change: 'turning_point', topic: '갑작스런 정전' },
    16_000,
  )
  assert.ok(spark)
  assert.equal(spark.type, 'spark:sensory_salience')

  // AmbientContextBus renders flat AIRI bullets without XML wrappers
  const bus = new AmbientContextBus()
  bus.set('desktop:focus', 'chrome.exe — 드라마 3화')
  bus.set('media:sensory', ['교실 정전'])
  const rendered = bus.renderFlatContext()
  assert.ok(rendered.startsWith('[Context]\n- desktop:focus:'))
  assert.ok(!rendered.includes('<context>'))
})

test('an observer suggestion on a minor change goes to the decision stage once', () => {
  const director = new ProactiveDirector(1000)
  const observation = { fact: '다음 회차에서는 실습 예시를 다룬다', change: 'minor', commentCandidate: true }
  const spark = director.onSensoryPerception(observation, 6500, { observedAt: 1000 })
  assert.equal(spark?.type, 'spark:sensory_salience')
  assert.equal(spark.at, 1000)
  assert.equal(director.applySparkDecision({ action: 'stay_silent' }, spark, 7000, { sharing: true }).spoken, null)
  assert.equal(director.onSensoryPerception(observation, 7600, { observedAt: 7300 }), null)
})

test('Quality & Etiquette Guardrails: blocks AI interrogators, Korean topic loops, and off-share double-texting', () => {
  // Awkward AI counselor / interrogator phrases blocked
  assert.equal(isAwkwardAiFiller('선생님들 간에 갈등이 심해지는 것 같아요. 무슨 일 때문에 이렇게 격해지는 걸까요?'), true)
  assert.equal(isAwkwardAiFiller('혹시 자세히 들려주실 수 있나요?'), true)
  assert.equal(isAwkwardAiFiller('선생님께서 학생들을 칭찬하시는 모습이 참 보기 좋네요!'), true)
  assert.equal(isAwkwardAiFiller('어, 방금 책상 내리친 거 봤어? 교장쌤 제대로 화났네.'), false)

  // Topic overlap catches paraphrased repeats
  assert.ok(
    topicOverlap('선생님들 간에 갈등이 심해지네.', '교무실 선생님들 갈등이 점점 격해지네.') >= 0.5,
  )

  // Off-share unanswered cap: at most 1 proactive message until user replies
  const director = new ProactiveDirector(1000)
  const spark1 = { type: 'spark:context_shift', at: 20_000, payload: { title: 'VS Code' } }
  assert.equal(director.canDispatchSpark(spark1, 20_000, { sharing: false }), true)

  const first = director.applySparkDecision(
    { action: 'speak', reason: '코딩 복귀', thought: '', watchFor: '', message: '오 다시 VS Code 켰네, 아까 그 오류 잡으러 가는 거야?' },
    spark1,
    20_000,
    { sharing: false },
  )
  assert.equal(first.action, 'speak')
  assert.ok(first.spoken)

  // Second off-share spark blocked until user replies
  const spark2 = { type: 'spark:context_shift', at: 90_000, payload: { title: 'YouTube' } }
  assert.equal(director.canDispatchSpark(spark2, 90_000, { sharing: false }), false)

  // User replies -> resets unanswered cap
  director.onUserMessage(95_000, 10)
  assert.equal(director.canDispatchSpark(spark2, 100_000, { sharing: false }), true)

  // Near-duplicate paraphrase blocked by topicOverlap
  const dup = director.applySparkDecision(
    { action: 'speak', reason: '중복', thought: '', watchFor: '', message: 'VS Code 다시 켜서 아까 오류 잡는 중이네.' },
    spark2,
    100_000,
    { sharing: true },
  )
  assert.equal(dup.action, 'stay_silent')
  assert.equal(dup.spoken, null)
})

test('the observer schedules a fresh sample even when fewer than 2 percent of pixels changed', () => {
  const director = new ProactiveDirector(1000)
  const first = { id: 'first', capturedAt: 9900, changedPixels: 0 }
  const latest = { id: 'latest', capturedAt: 13_000, changedPixels: 0.003 }
  assert.equal(director.shouldPerceiveNow(10000, { sharing: true, frame: first }), true)
  director.markPerceived(first, null)
  director.memory.record(first.capturedAt, { fact: '첫 화면', change: 'minor' })
  assert.equal(director.shouldPerceiveNow(13201, { sharing: true, frame: latest }), true)
  director.markPerceived(latest, null)
  assert.equal(director.shouldPerceiveNow(17000, { sharing: true, frame: latest, catchUp: true }), false)
})

test('A live observation does not complete the unseen warning, and the archive reads it later', async () => {
  const { SceneTimeline } = await import('../web/scene-timeline.mjs')
  const director = new ProactiveDirector(1000)
  const book = new SceneTimeline()
  const frame = (capturedAt, image) => ({ id: String(capturedAt), capturedAt, image, changedPixels: 0.5 })
  const before = frame(9900, 'slide')
  const warning = frame(11000, 'warning')
  const after = frame(13000, 'slide')
  book.frame(null, before)
  book.split(warning.capturedAt)
  book.frame(before, warning)
  book.split(after.capturedAt)
  book.frame(warning, after)

  assert.equal(director.shouldPerceiveNow(13001, { sharing: true, frame: after }), true)
  director.markPerceived(after, null)
  director.onSensoryPerception({ fact: '슬라이드가 보임', change: 'minor' }, 14400, { observedAt: after.capturedAt })
  assert.ok(director.memory.formatForPrompt(12999) === '')
  assert.match(director.memory.latest(), /슬라이드/)
  assert.equal(book.pendingFrame(14500, after.image).image, warning.image)
  const oldest = book.next(14500)
  assert.equal(oldest.frames.at(-1).id, before.id)
  assert.ok(book.commit(oldest, oldest.revision, '슬라이드 재생 중'))
  const row = book.next(14500)
  const evidence = book.archiveSnapshot(row)
  assert.ok(evidence.frames.some(item => item.id === warning.id))
  book.observe(11900, 'lines', { source: 'transcript', start: 11100, end: 11900, text: '파일을 찾을 수 없습니다.' })
  assert.equal(book.commit(row, evidence.revision, '오래된 결과'), false)
  const refreshed = book.archiveSnapshot(row)
  assert.equal(refreshed.dialogue[0].end, 11900)
  assert.ok(book.commit(row, refreshed.revision, '11초에 파일을 찾을 수 없다는 경고창이 나타났습니다.'))
  assert.match(book.context(14500, '경고창').related[0].note, /경고창/)
  assert.equal(book.dropped, 0)
})
