import test from 'node:test'
import assert from 'node:assert/strict'
import { EpisodeEngine, isCleanReadableLine } from '../web/episode-engine.mjs'

test('pure dialogue history: never bakes telemetry log dumps or fake banmal turn into recentTurns', () => {
  const eng = new EpisodeEngine()
  eng.syncMedia({
    title: '출하 만화 결말 총정리 - YouTube',
    artist: '만화채널',
    videoId: 'yt123456789',
    durationMs: 600_000,
    positionMs: 30_000,
    playbackStatus: 'playing',
    captionAvailable: true,
  }, 1_000)

  eng.ingestCaptions([
    { startMs: 1_000, text: '소드마스터 야마토식 엔딩은 인기 하락으로 연재가 급하게 종료되는 출하 결말을 뜻합니다.' },
    { startMs: 8_000, text: '작가에게 단 3페이지만 주고 모든 복선을 끝내라고 한 일화가 유명하죠.' },
  ], 2_000)

  const t1 = eng.prepareUserTurn('급하게 마무리 되는 경우만을 말하는 거 아니야?', 3_000)
  // No fake banmal assistant turn at index 1!
  assert.equal(t1.messages.length, 1)
  assert.equal(t1.messages[0].role, 'user')
  // Spoken transcript already exists & question is conceptual -> must NOT hijack with distracting image!
  assert.equal(t1.attachFrame, false)

  eng.commitTurn(t1.cleanUserUtterance, '응 맞아, 인기 떨어져서 급하게 조기 종료당하는 경우를 말해.', {
    maxJournalId: t1.maxJournalId,
    nowMs: 3_500,
  })

  // History MUST contain ONLY pure user & assistant dialogue, zero `[참고 배경]` or `[화면OCR]` dumps!
  assert.equal(eng.recentTurns.length, 2)
  assert.equal(eng.recentTurns[0].content, '급하게 마무리 되는 경우만을 말하는 거 아니야?')
  assert.doesNotMatch(eng.recentTurns[0].content, /참고 배경|자막|OCR/)

  // Next turn: user corrects/debates while a new scene cut flashed on screen
  eng.ingestVisualTick({ capturedAt: 5_000, sceneCut: true, newOcrLines: ['완결편으로 나누어져 있습니다'] }, 5_000)
  const t2 = eng.prepareUserTurn('나루토의 기원이 아니라 해당 작가의 신작이라는 말이잖아', 5_500)
  // Rebuttal must NEVER attach a distracting new screen frame!
  assert.equal(t2.attachFrame, false)

  // Explicit visual question MUST attach 1280px screen frame!
  const t3 = eng.prepareUserTurn('지금 화면 왼쪽 위 닉네임 뭐라고 적혀 있어?', 6_000)
  assert.equal(t3.attachFrame, true)
})

test('filters broken garbled OCR jamo strings while preserving valid Korean text', () => {
  assert.equal(isCleanReadableLine('울트라슈퍼 44빼그넖 일타맛!', 'ocr'), false)
  assert.equal(isCleanReadableLine('ㅋㅋㅋ', 'ocr'), false)
  assert.equal(isCleanReadableLine('소드마스터 야마토식 엔딩', 'ocr'), true)
})

test('enforces 10s short / 20s normal proactive cooldowns and skips incomplete dangling clauses', () => {
  const eng = new EpisodeEngine()
  eng.syncMedia({
    title: '일반 해설 영상',
    durationMs: 600_000,
    playbackStatus: 'playing',
    captionAvailable: true,
  }, 1_000)

  // Half-finished dangling clause ending in particle '이' while captions are streaming -> wait!
  eng.ingestCaptions([{ startMs: 1_000, text: '독자는 당연히 지금까지 이어온 주인공들의 치열한 싸움이' }], 2_000)
  assert.equal(eng.evaluateProactiveTrigger(2_500).reason, 'incomplete_clause')

  // Sentence finishes cleanly -> allowed!
  eng.ingestCaptions([{ startMs: 3_000, text: '단 3페이지 만에 끝나버려서 모두 경악했습니다.' }], 3_000)
  assert.equal(eng.evaluateProactiveTrigger(3_500).allow, true)

  const pro = eng.prepareProactiveTurn(3_500)
  eng.commitTurn('', '헐 겨우 3페이지 만에 끝내버렸다고? 작가도 멘붕 왔겠네 ㅋㅋ', {
    isProactive: true,
    maxJournalId: pro.maxJournalId,
    nowMs: 4_000,
  })

  // Normal video enforces 20s cooldown (blocks at +12s, allows at +21s)
  eng.ingestCaptions([{ startMs: 15_000, text: '토리코의 후반부 급전개와 풀코스 결말은 팬들조차 당황하게 만들었습니다.' }], 16_000)
  assert.equal(eng.evaluateProactiveTrigger(16_000).reason, 'cooldown')
  assert.equal(eng.evaluateProactiveTrigger(25_000).allow, true)
  eng.markProactiveSilent({ maxJournalId: eng.journal.at(-1).id, newestFrameMs: 25_000 })

  // 0ms CPU chapter-transition gate skips filler chapter introductions without burning GPU slot
  eng.ingestCaptions([{ startMs: 30_000, text: '다음으로 살펴볼 두 번째 사례는 2019년에 연재를 시작한 SF 만화입니다.' }], 50_000)
  assert.equal(eng.evaluateProactiveTrigger(50_500).reason, 'transition_filler')
})

test('preserves during-answer speech without loss when proactive stays silent', () => {
  const eng = new EpisodeEngine()
  eng.syncMedia({ title: '애니 리뷰', durationMs: 45_000, playbackStatus: 'playing', captionAvailable: true }, 1_000)
  eng.ingestCaptions([{ startMs: 1_000, text: '하치마루는 사무라이 에이트의 주인공입니다.' }], 1_500)

  const pro = eng.prepareProactiveTurn(2_000)
  eng.markProactiveSilent({ maxJournalId: pro.maxJournalId, newestFrameMs: 2_000 })

  const userTurn = eng.prepareUserTurn('주인공 이름이 누구라고?', 3_000)
  assert.match(userTurn.messages.at(-1).content, /하치마루/)
})
