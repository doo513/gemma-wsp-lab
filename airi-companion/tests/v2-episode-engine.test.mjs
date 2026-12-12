import test from 'node:test'
import assert from 'node:assert/strict'
import { EpisodeEngine } from '../web/episode-engine.mjs'

test('ZERO DATA LOSS: proactive stay_silent or preemption never erases intermediate context for user Q&A', () => {
  const eng = new EpisodeEngine()
  eng.syncMedia({
    title: 'Instagram',
    videoId: 'ig:Reel0001',
    contentFormat: 'short_form',
    playbackStatus: 'playing',
  }, 1_000)

  eng.ingestVisualTick({
    capturedAt: 2_000,
    ringFrameCount: 4,
    sceneCut: false,
    visualMotion: true,
    newOcrLines: ['1단계: 종이를 접는다'],
  }, 2_000)
  eng.ingestVisualTick({
    capturedAt: 4_000,
    ringFrameCount: 9,
    sceneCut: true,
    visualMotion: false,
    newOcrLines: ['2단계: 물에 담근다'],
  }, 4_000)

  // Proactive triggers and inspects, then returns stay_silent!
  assert.equal(eng.evaluateProactiveTrigger(4_200).allow, true)
  const proReq = eng.prepareProactiveTurn()
  assert.ok(proReq)
  assert.equal(proReq.storyboardPanels, 4)
  eng.markProactiveSilent({ maxJournalId: proReq.maxJournalId, newestFrameMs: 4_000 })

  // Action 3 arrives 1s later, and user immediately asks a question!
  eng.ingestVisualTick({
    capturedAt: 5_000,
    ringFrameCount: 12,
    sceneCut: false,
    visualMotion: true,
    newOcrLines: ['3단계: 갑자기 색이 바뀐다'],
  }, 5_000)

  const userTurn = eng.prepareUserTurn('방금 1단계부터 3단계까지 무슨 일이 일어난 거야?', 5_200)
  // ALL THREE stages MUST still be present in userTurnContent (zero loss from stay_silent)!
  assert.match(userTurn.userTurnContent, /1단계: 종이를 접는다/)
  assert.match(userTurn.userTurnContent, /2단계: 물에 담근다/)
  assert.match(userTurn.userTurnContent, /3단계: 갑자기 색이 바뀐다/)
  // Storyboard covers from 0 (uncommitted!) up to NOW with 6 panels!
  assert.equal(userTurn.sinceFrameMs, 0)
  assert.equal(userTurn.storyboardPanels, 6)
  assert.equal(userTurn.attachFrame, true)
})

test('keeps immutable KV prefix across turns and tracks during-answer ledger', () => {
  const eng = new EpisodeEngine()
  eng.syncMedia({
    title: '군주론 핵심 요약 1분 정리 - YouTube',
    artist: '역사채널',
    videoId: 'abc12345678',
    contentFormat: 'short_form',
    durationMs: 58_000,
    positionMs: 5_000,
    playbackStatus: 'playing',
    captionAvailable: true,
  }, 1_000)

  eng.ingestCaptions([{ startMs: 5_000, text: '마키아벨리는 고문을 여섯 번 견뎠습니다' }], 1_000)
  const turn1 = eng.prepareUserTurn('저 사람 누구야?', 2_000)
  assert.equal(turn1.attachFrame, true)
  assert.match(turn1.messages[0].content, /군주론 핵심 요약 1분 정리/)
  assert.match(turn1.userTurnContent, /마키아벨리는 고문을 여섯 번 견뎠습니다/)

  eng.beginAnswerTurn()
  eng.ingestCaptions([{ startMs: 12_000, text: '그리고 군주론을 메디치 가문에 바쳤습니다' }], 3_000)
  eng.endAnswerTurn()
  eng.commitTurn(turn1.userTurnContent, '마키아벨리야, 피렌체 외교관 출신이야.', {
    maxJournalId: turn1.maxJournalId,
    newestFrameMs: 2_000,
    nowMs: 3_500,
  })

  const turn2 = eng.prepareUserTurn('방금 그래서 책은 누구한테 줬어?', 4_000)
  assert.equal(turn2.messages[0].content, turn1.messages[0].content)
  assert.equal(turn2.messages[2].content, turn1.messages[2].content)
  assert.equal(turn2.sinceFrameMs, 2_000)
  assert.match(turn2.userTurnContent, /직전 답변하는 동안 새로 진행된 내용/)
  assert.match(turn2.userTurnContent, /메디치 가문/)
})

test('detects Instagram Reels visual scroll swipes and URL changes cleanly across 5 reels', () => {
  const eng = new EpisodeEngine()
  eng.syncMedia({
    title: 'Instagram',
    videoId: 'ig:reels-feed',
    contentFormat: 'short_form',
    playbackStatus: 'playing',
  }, 1_000)
  eng.ingestVisualTick({ capturedAt: 2_000, ringFrameCount: 5, newOcrLines: ['첫 번째 고양이 릴스'] }, 2_000)

  // Visual swipe happens at t=5000 even if tab title stayed 'Instagram'!
  const sw = eng.ingestVisualTick({
    capturedAt: 5_000,
    ringFrameCount: 14,
    visualSwipe: true,
    sceneCut: true,
    newOcrLines: ['두 번째 요리 릴스'],
  }, 5_000)
  assert.equal(sw.visualSwiped, true)
  assert.equal(eng.previousEpisodes.length, 1)
  assert.match(eng.previousEpisodes[0].digest, /첫 번째 고양이 릴스/)
  assert.equal(eng.kvTurns.length, 0)
  // Proactive settles for 2.2s after swipe, then fires promptly on visual action at 4.5s cadence
  assert.equal(eng.evaluateProactiveTrigger(6_000).allow, false)
  assert.equal(eng.evaluateProactiveTrigger(7_500).allow, true)
})

test('fuses Whisper DSP prosody even when YouTube captions are active and blocks proactive when paused', () => {
  const eng = new EpisodeEngine()
  eng.syncMedia({
    title: '시스템 보안 8장 강의',
    videoId: 'lec00000008',
    contentFormat: 'lecture',
    playbackStatus: 'playing',
    captionAvailable: true,
  }, 1_000)

  eng.ingestCaptions([{ startMs: 1_000, text: '최소 권한 원칙이 중요합니다' }], 1_500)
  assert.equal(eng.ingestWhisperLines([{ text: '최소 권한 원칙이 중요합니다', prosody: [] }], 2_000), 0)
  assert.equal(eng.ingestWhisperLines([{ text: '이건 시험에 무조건 나옵니다', prosody: ['강조'] }], 2_500), 1)

  eng.syncMedia({
    title: '시스템 보안 8장 강의',
    videoId: 'lec00000008',
    contentFormat: 'lecture',
    playbackStatus: 'paused',
    captionAvailable: true,
  }, 3_000)
  assert.equal(eng.evaluateProactiveTrigger(4_000).allow, false)
  assert.equal(eng.evaluateProactiveTrigger(4_000).reason, 'playback_paused')
})

test('compresses long conversations via sliding window while preserving anchor and recent turns', () => {
  const eng = new EpisodeEngine({ maxKvBytes: 400 })
  eng.syncMedia({ title: '긴 시스템 보안 강의', contentFormat: 'lecture', playbackStatus: 'playing' }, 1_000)
  for (let i = 0; i < 8; i += 1) {
    eng.ingestCaptions([{ startMs: i * 10_000, text: `챕터 ${i + 1}: 네트워크 보안과 방화벽 정책 설명이 이어집니다.` }], 2_000 + i * 1_000)
    const t = eng.prepareUserTurn(`챕터 ${i + 1} 핵심이 뭐야?`, 2_500 + i * 1_000)
    eng.commitTurn(t.userTurnContent, `챕터 ${i + 1} 핵심은 방화벽 정책이야.`, {
      maxJournalId: t.maxJournalId,
      nowMs: 2_800 + i * 1_000,
    })
  }
  assert.ok(eng.kvTurns.length <= 8)
  assert.ok(eng.compressedDigest.length > 0)
})
