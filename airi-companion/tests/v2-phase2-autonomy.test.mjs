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
