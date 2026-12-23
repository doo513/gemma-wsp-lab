import test from 'node:test'
import assert from 'node:assert/strict'
import { EpisodeEngine } from '../web/episode-engine.mjs'

test('Phase 2 REQ-ACT-01: event-driven triggers fire early on scene cut/caption burst/desktop error while static scenes stay quiet', () => {
  const engine = new EpisodeEngine({
    beatIntervalMs: 16_000,
    minEventBeatGapMs: 4_500,
    postCutSettleMs: 3_500,
    minEpisodeWarmupMs: 0,
  })
  const t0 = 2_000_000
  engine.syncMedia({
    app: 'chrome',
    title: '뉴스 속보 및 경기 해설',
    url: 'https://www.youtube.com/watch?v=news2026',
    positionMs: 10_000,
    durationMs: 900_000,
    playbackStatus: 'playing',
  }, t0)

  engine.ingestVisualTick({
    lastEncodedMs: t0 + 5_000,
    captureStale: false,
    sceneCut: false,
    motionEnergy: 10,
    tileMaxScore: 0.1,
  }, t0 + 5_000)
  engine.ingestBeat('스튜디오 | 앵커 | 오프닝 헤드라인 소개', {
    mediaPosMs: 10_000,
    newestFrameMs: t0 + 5_000,
    frameIds: [1],
    nowMs: t0 + 5_000,
  })

  // At +6s (well below 16s fallback), routine motion does NOT fire yet
  engine.ingestVisualTick({
    lastEncodedMs: t0 + 11_000,
    captureStale: false,
    sceneCut: false,
    motionEnergy: 12,
    tileMaxScore: 0.1,
  }, t0 + 11_000)
  assert.equal(engine.shouldObserveBeat(t0 + 11_000, { allowConcurrentObserve: true }).allow, false)

  // Real scene cut fires immediately past minEventBeatGapMs (4.5s)!
  engine.ingestVisualTick({
    lastEncodedMs: t0 + 11_500,
    captureStale: false,
    sceneCut: true,
    motionEnergy: 50,
    tileMaxScore: 0.72,
  }, t0 + 11_500)
  const cutRes = engine.shouldObserveBeat(t0 + 11_500, { allowConcurrentObserve: true })
  assert.equal(cutRes.allow, true)
  assert.equal(cutRes.reason, 'event_scene_cut')

  // Reset via beat, then caption burst triggers early
  engine.ingestBeat('경기장 | 해설진 | 전반 15분 득점 장면 리플레이', {
    mediaPosMs: 17_000,
    newestFrameMs: t0 + 11_500,
    frameIds: [2],
    nowMs: t0 + 11_500,
  })
  engine.ingestVisualTick({
    lastEncodedMs: t0 + 17_000,
    captureStale: false,
    sceneCut: false,
    motionEnergy: 15,
    tileMaxScore: 0.15,
  }, t0 + 17_000)
  engine.ingestCaptionLine({ kind: 'caption', text: '여기서 오프사이드 판정이 VAR로 넘어갑니다.', wallMs: t0 + 16_000 })
  engine.ingestCaptionLine({ kind: 'caption', text: '라인을 다시 그어보는 화면이 나오네요.', wallMs: t0 + 17_000 })
  const capRes = engine.shouldObserveBeat(t0 + 17_000, { allowConcurrentObserve: true })
  assert.equal(capRes.allow, true)
  assert.equal(capRes.reason, 'event_caption_burst')

  // Reset via beat, then browser debugging error injects event trigger immediately
  engine.ingestBeat('경기장 | VAR실 | 오프사이드 라인 판독 중', {
    mediaPosMs: 22_000,
    newestFrameMs: t0 + 17_000,
    frameIds: [3],
    nowMs: t0 + 17_000,
  })
  engine.ingestDesktopSnapshot({
    observedAtMs: t0 + 22_500,
    isMediaPlaybackUrl: false,
    url: 'http://127.0.0.1:4190/debug.html',
    activeTarget: { hwnd: 3333, title: 'Debug Console', exe: 'chrome' },
    errors: [{ fingerprint: 'fp-timeout', category: 'http_network', summary: '504 Gateway Timeout' }],
    interactiveControls: [],
  }, t0 + 22_500)
  const errRes = engine.shouldObserveBeat(t0 + 22_500, { allowConcurrentObserve: true })
  assert.equal(errRes.allow, true)
  assert.equal(errRes.reason, 'event_desktop_error')
})

test('Phase 2 REQ-MEM-02: TaskMemory injects prior tool args and results into subsequent user turn', () => {
  const engine = new EpisodeEngine()
  engine.recordToolOutcome({
    goal: '504 타임아웃 조사',
    tool: 'web_search',
    reason: 'agent_tool_call',
    args: '{"query":"envoy 504 upstream timeout"}',
    result: 'route timeout 15s 기본값 문서 확인',
    wallMs: Date.now(),
  })
  const turn = engine.prepareUserTurn('방금 찾은 자료 말고 다른 방향으로 더 검색해줘')
  const joined = turn.messages.map(m => m.content).join('\n')
  assert.match(joined, /\[이전 도구 실행 기억\]/)
  assert.match(joined, /envoy 504 upstream timeout/)
  assert.match(joined, /route timeout 15s/)
})

test('Phase 3 live-chat isolation, Track A VOD 1-shot pre-index spoiler cursor, and periodic VLM polling bypass', () => {
  const t0 = 5_000_000
  const liveEng = new EpisodeEngine({ beatIntervalMs: 16_000, minEventBeatGapMs: 4_500, minEpisodeWarmupMs: 0 })
  liveEng.syncMedia({ title: '[LIVE] YTN 실시간 뉴스', videoId: 'aZyD6EPl6KU', isLive: true, playbackStatus: 'playing' }, t0)
  liveEng.ingestVisualTick({ lastEncodedMs: t0 + 5_000, captureStale: false, sceneCut: false }, t0 + 5_000)
  liveEng.ingestBeat('스튜디오 | 앵커 | 오프닝 뉴스', { mediaPosMs: 5_000, newestFrameMs: t0 + 5_000, nowMs: t0 + 5_000 })
  liveEng.ingestVisualTick({ lastEncodedMs: t0 + 11_000, captureStale: false, sceneCut: false }, t0 + 11_000)

  // Viewer live chat MUST go into `liveChatArchive`, NOT `speechArchive` and NOT trigger `event_caption_burst`!
  assert.equal(liveEng.ingestCaptionLine({ kind: 'chat', author: 'user1', text: '정치 얘기 도배1', wallMs: t0 + 9_000 }), true)
  assert.equal(liveEng.ingestCaptionLine({ kind: 'chat', author: 'user2', text: '정치 얘기 도배2', wallMs: t0 + 10_000 }), true)
  assert.equal(liveEng.liveChatArchive.length, 2)
  assert.equal(liveEng.speechArchive.length, 0)
  assert.equal(liveEng.unseenTranscriptCount, 0)
  assert.equal(liveEng.shouldObserveBeat(t0 + 11_000, { allowConcurrentObserve: true }).allow, false)

  // Track A VOD: full pre-index loaded once -> skips periodic VLM polling and masks future spoilers!
  const vodEng = new EpisodeEngine({ minEpisodeWarmupMs: 0 })
  vodEng.syncMedia({ title: '다큐 요약', videoId: 'vod123', isLive: false, positionMs: 30_000, durationMs: 300_000, playbackStatus: 'playing' }, t0)
  vodEng.ingestVisualTick({ lastEncodedMs: t0 + 5_000, captureStale: false, sceneCut: true }, t0 + 5_000)
  const indexed = vodEng.ingestVodIndex({
    videoId: 'vod123',
    description: '전반적인 사건 전개 설명',
    chapters: [
      { startMs: 0, title: '도입' },
      { startMs: 180_000, title: '최종 반전 결말' },
    ],
    segments: [
      { startMs: 5_000, text: '첫 번째 도입 문장입니다.' },
      { startMs: 15_000, text: '두 번째 배경 설명입니다.' },
      { startMs: 25_000, text: '세 번째 현재 진행 문장입니다.' },
      { startMs: 120_000, text: '중반부 비밀이 드러납니다.' },
      { startMs: 210_000, text: '스포일러: 범인은 집사였습니다.' },
    ],
    wallMs: t0 + 6_000,
  })
  assert.equal(indexed, true)
  assert.equal(vodEng.hasVodIndexCoverage(), true)
  assert.equal(vodEng.shouldObserveBeat(t0 + 20_000, { allowConcurrentObserve: true }).reason, 'vod_indexed_on_demand_only')

  const normalTurn = vodEng.prepareUserTurn('지금까지 어떤 얘기야?', t0 + 20_000)
  const normalTxt = normalTurn.messages.map(m => m.content).join('\n')
  assert.match(normalTxt, /세 번째 현재 진행/)
  assert.doesNotMatch(normalTxt, /범인은 집사/)
  assert.doesNotMatch(normalTxt, /최종 반전 결말/)

  const spoilerTurn = vodEng.prepareUserTurn('전체 요약해줘 결말까지', t0 + 21_000)
  const spoilerTxt = spoilerTurn.messages.map(m => m.content).join('\n')
  assert.match(spoilerTxt, /범인은 집사/)
  assert.match(spoilerTxt, /최종 반전 결말/)
})
