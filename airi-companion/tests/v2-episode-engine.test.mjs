import test from 'node:test'
import assert from 'node:assert/strict'
import { EpisodeEngine, isCleanArchiveLine } from '../web/episode-engine.mjs'

test('always attaches 2-frame vision + native audio on normal chat, upgrades to 1280px on detail queries, and skips distracting media on rebuttals', () => {
  const eng = new EpisodeEngine()
  eng.syncMedia({
    title: '쿵푸팬더 전설의 마스터들의 흑역사 - YouTube',
    artist: '애니리뷰',
    videoId: 'ytKfp001234',
    durationMs: 600_000,
    positionMs: 15_000,
    playbackStatus: 'playing',
  }, 10_000)

  // Normal question -> ALWAYS eyes + ears open (768px 2 frames + native audio!)
  const t1 = eng.prepareUserTurn('지금 싸우는 장면 작화 어때?', 15_000)
  assert.equal(t1.attachFrame, true)
  assert.equal(t1.attachPair, true)
  assert.equal(t1.hdDetail, false)
  assert.equal(t1.attachAudio, true)
  assert.equal(t1.usedArchive, false)

  eng.commitTurn(t1.cleanUserUtterance, '방금 액션 연출 진짜 부드럽고 역동적이네!', {
    newestFrameMs: 15_000,
    newestAudioMs: 15_000,
    mediaId: 'req-1',
    nowMs: 15_500,
  })

  // Direct verbal rebuttal -> skips distracting new frame/audio to focus on user correction!
  const t2 = eng.prepareUserTurn('나루토의 기원이 아니라 해당 작가의 신작이라는 말이잖아', 20_000)
  assert.equal(t2.attachFrame, false)
  assert.equal(t2.attachAudio, false)
  // Previous turn carries its mediaId for KV cache reuse
  assert.equal(t2.messages[0].mediaId, 'req-1')

  // Explicit small-text / chart question -> upgrades to 1280px HD!
  const t3 = eng.prepareUserTurn('지금 화면 왼쪽 그래프 2026년 수치가 몇 퍼센트라고 적혀 있어?', 25_000)
  assert.equal(t3.attachFrame, true)
  assert.equal(t3.hdDetail, true)
  assert.equal(t3.attachAudio, true)
})

test('strictly isolates Whisper to long-term archive (>18s old) and filters Hanja/garbled lines', () => {
  assert.equal(isCleanArchiveLine('습부는 그驪로 끝낫고'), false)
  assert.equal(isCleanArchiveLine('울트라슈퍼 44빼그넖 일타맛!'), false)
  assert.equal(isCleanArchiveLine('편집부가 작가에게 단 3페이지만 주고 끝내라고 통보했습니다.'), true)

  const eng = new EpisodeEngine({ archiveMinAgeMs: 18_000 })
  eng.syncMedia({ title: '출하 만화 결말 총정리', durationMs: 600_000, playbackStatus: 'playing' }, 1_000)

  // Archived at t=5s (early) and t=50s (recent)
  eng.ingestWhisperArchive([
    { end: 5_000, text: '편집부가 작가에게 단 3페이지만 주고 모든 복선을 끝내라고 통보했습니다.' },
    { end: 5_500, text: '습부는 그驪로 끝낫고' }, // Hanja noise must be dropped
    { end: 50_000, text: '방금 나온 최근 10초 대사는 원음이 처리합니다.' },
  ], 50_000)
  assert.equal(eng.speechArchive.length, 2)

  // Normal live turn at t=55s -> MUST NOT inject Whisper archive!
  const liveTurn = eng.prepareUserTurn('지금 분위기 왜 이래?', 55_000)
  assert.equal(liveTurn.usedArchive, false)
  assert.doesNotMatch(liveTurn.messages.at(-1).content, /3페이지|방금 나온 최근 10초/)

  // Past recall question at t=56s -> pulls ONLY older (>18s ago) archive, never the 6s-old recent line!
  const pastTurn = eng.prepareUserTurn('근데 아까 초반에 몇 페이지 만에 끝내라고 통보받았었지?', 56_000)
  assert.equal(pastTurn.usedArchive, true)
  assert.match(pastTurn.messages.at(-1).content, /3페이지/)
  assert.doesNotMatch(pastTurn.messages.at(-1).content, /방금 나온 최근 10초/)
})

test('retains mediaId on only the last 2 user turns for KV cache hits while keeping pure text history', () => {
  const eng = new EpisodeEngine({ kvMediaTurns: 2 })
  eng.syncMedia({ title: '애니메이션 1화', durationMs: 1_400_000, playbackStatus: 'playing' }, 1_000)

  for (let i = 1; i <= 3; i += 1) {
    eng.commitTurn(`질문 ${i}`, `답변 ${i}`, { mediaId: `mid-${i}`, nowMs: i * 10_000 })
  }
  const t4 = eng.prepareUserTurn('질문 4', 40_000)
  const userMsgs = t4.messages.filter(m => m.role === 'user')
  // userMsgs = [질문1, 질문2, 질문3, 질문4(active)] -> only 질문2 & 질문3 carry mediaId!
  assert.equal(userMsgs[0].mediaId, undefined)
  assert.equal(userMsgs[1].mediaId, 'mid-2')
  assert.equal(userMsgs[2].mediaId, 'mid-3')
})

test('proactive gate respects 10s episode warmup, mid-speech pause wait, and 12s/20s cooldowns using native A/V signals', () => {
  const eng = new EpisodeEngine()
  eng.syncMedia({ title: '애니 리뷰', durationMs: 600_000, playbackStatus: 'playing' }, 10_000)
  eng.ingestAudioStatus({ receivingAudio: true, voicedNow: false, kind: 'speech', lastSignalMs: 16_000 }, 16_000)

  // Before 10s warmup -> blocked!
  assert.equal(eng.evaluateProactiveTrigger(17_000).reason, 'episode_warmup')

  // After 10s warmup, while actively speaking (<11s continuous) -> waits for natural pause!
  eng.ingestAudioStatus({ receivingAudio: true, voicedNow: true, kind: 'speech', lastSignalMs: 21_000 }, 21_000)
  assert.equal(eng.evaluateProactiveTrigger(21_500).reason, 'mid_speech_wait')

  // Speech pauses naturally -> allowed!
  eng.ingestAudioStatus({ receivingAudio: true, voicedNow: false, kind: 'speech', lastSignalMs: 22_000 }, 22_000)
  const gate = eng.evaluateProactiveTrigger(22_500)
  assert.equal(gate.allow, true)
  assert.equal(gate.reason, 'native_audio_beat')

  const pro = eng.prepareProactiveTurn(22_500)
  assert.equal(pro.attachFrame, true)
  assert.equal(pro.attachAudio, true)

  eng.markProactiveSilent({ newestFrameMs: 22_500, newestAudioMs: 22_000, nowMs: 22_500 })
  // Immediately inside 20s cooldown -> blocked!
  eng.ingestAudioStatus({ receivingAudio: true, voicedNow: false, kind: 'speech', lastSignalMs: 30_000 }, 30_000)
  assert.equal(eng.evaluateProactiveTrigger(30_500).reason, 'cooldown')
})
