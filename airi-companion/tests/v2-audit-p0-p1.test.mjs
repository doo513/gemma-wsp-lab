import test from 'node:test'
import assert from 'node:assert/strict'
import { EpisodeEngine } from '../web/episode-engine.mjs'

test('Audit P0 BUG-1: starting a video episode preserves restored StateCard, TaskMemory, and desktop.* state', () => {
  const engine = new EpisodeEngine()
  const ok = engine.ledger.restoreSessionPayload({
    sessionId: 'ses-prev-01',
    status: 'restored',
    stateCard: {
      sessionId: 'ses-prev-01',
      status: 'restored',
      mediaTitle: '이전 경기 영상',
      entries: [
        { key: 'score', namespace: 'media', value: '서울 2:1 부산', conf: 'confirmed', trust: 'untrusted_media', updatedAtMs: 1000 },
        { key: 'vm_ram', namespace: 'desktop', value: '8GB로 변경됨', conf: 'confirmed', trust: 'observed_ui', updatedAtMs: 1200 },
      ],
      tasks: [
        { stepId: 'task-0001', atMs: 1300, goal: '503 조사', tool: 'web_search', result: 'timeout 확인', error: null, nextStep: '' },
      ],
    },
    recentEvents: [
      { eventId: 'evt-000001', sessionId: 'ses-prev-01', source: 'desktop_uia', observedAtMs: 1200, summary: 'VM 설정 8GB 변경', status: 'observed', evidence: [] },
    ],
  })
  assert.equal(ok, true)

  // Opening/connecting a new video MUST NOT wipe the restored session!
  engine.syncMedia({
    app: 'chrome',
    title: '새 뉴스 영상',
    url: 'https://www.youtube.com/watch?v=news02',
    positionMs: 10_000,
    durationMs: 300_000,
    playbackStatus: 'playing',
  }, 5000)

  assert.equal(engine.ledger.sessionId, 'ses-prev-01')
  assert.equal(engine.ledger.tasks.length, 1)
  assert.ok(engine.ledger.stateCard.has('desktop.vm_ram'))
  // A different video may reuse the session and desktop state, never the old score.
  assert.equal(engine.ledger.stateCard.has('media.score'), false)

  // After transitioning to active and switching to a second video, desktop.* survives while transient media.* resets!
  engine.ledger.sessionStatus = 'active'
  engine.syncMedia({
    app: 'chrome',
    title: '두 번째 영상',
    url: 'https://www.youtube.com/watch?v=news03',
    positionMs: 5_000,
    durationMs: 300_000,
    playbackStatus: 'playing',
  }, 9000)
  assert.ok(engine.ledger.stateCard.has('desktop.vm_ram'))
  assert.equal(engine.ledger.stateCard.has('media.score'), false)
})

test('Audit P0 BUG-6 & BUG-7: VOD chatter respects allowVodChatter and observe prefix includes L0 StateCard', () => {
  const engine = new EpisodeEngine({ beatIntervalMs: 10_000, minEpisodeWarmupMs: 0 })
  const t0 = 3_000_000
  engine.syncMedia({
    app: 'chrome',
    title: '해설 VOD 영상',
    url: 'https://www.youtube.com/watch?v=vod01',
    positionMs: 20_000,
    durationMs: 600_000,
    isLive: false,
    playbackStatus: 'playing',
  }, t0)
  engine.ingestVisualTick({
    lastEncodedMs: t0 + 5_000,
    captureStale: false,
    sceneCut: true,
    motionEnergy: 40,
    tileMaxScore: 0.65,
  }, t0 + 5_000)

  engine.ingestVodIndex({
    videoId: 'vod01',
    title: '해설 VOD 영상',
    segments: [
      { startMs: 1000, text: '첫 번째 문장입니다.' },
      { startMs: 5000, text: '두 번째 문장입니다.' },
      { startMs: 10000, text: '세 번째 문장입니다.' },
      { startMs: 15000, text: '네 번째 문장입니다.' },
      { startMs: 20000, text: '다섯 번째 문장입니다.' },
    ],
    wallMs: t0 + 1_000,
  })
  assert.equal(engine.hasVodIndexCoverage(), true)

  // Routine polling stays OFF on indexed VODs...
  const routine = engine.shouldObserveBeat(t0 + 5_000, { allowConcurrentObserve: true, allowVodChatter: false })
  assert.equal(routine.allow, false)
  assert.equal(routine.reason, 'vod_indexed_on_demand_only')

  // ...but explicit `영상 수다 ON` with an active event CAN still fire!
  const chatter = engine.shouldObserveBeat(t0 + 5_000, { allowConcurrentObserve: true, allowVodChatter: true })
  assert.equal(chatter.allow, true)

  // BUG-7: L0 StateCard is now injected into `prepareBeatObservation` prefix so model sees existing keys
  engine.ledger.applyStateDelta([{ op: 'set', key: 'score', val: '서울 2:1 부산', conf: 'confirmed' }], {
    namespace: 'media',
    trust: 'untrusted_media',
    eventId: 'evt-1',
    mediaPosMs: 20_000,
    playbackGen: 1,
    wallMs: t0 + 4_000,
  })
  const prep = engine.prepareBeatObservation(t0 + 5_000, { allowSpeak: true })
  assert.match(prep.stableTimelinePrefix || '', /\[상태 카드\]/)
  assert.match(prep.stableTimelinePrefix || '', /media\.score/)
})
