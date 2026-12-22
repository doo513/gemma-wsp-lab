import test from 'node:test'
import assert from 'node:assert/strict'
import { EpisodeEngine, EventLedger } from '../web/episode-engine.mjs'

test('Phase 1 EventLedger: unified schema, user correction lineage, task memory, and rewind isolation', () => {
  const ledger = new EventLedger({ sessionId: 'ses-test-1' })

  const mediaEvt = ledger.appendEvent({
    source: 'media',
    observedAtMs: 10_000,
    interpretedAtMs: 11_200,
    appOrUrl: 'https://www.youtube.com/watch?v=sports01',
    mediaPositionMs: 42_000,
    playbackGen: 1,
    eventType: 'media_beat',
    summary: '해설 | 공격수 | 역습 돌파 후 슈팅',
    evidence: ['frame-12', 'frame-14'],
    status: 'observed',
  })
  const deskEvt = ledger.appendEvent({
    source: 'desktop_uia',
    observedAtMs: 12_000,
    interpretedAtMs: 12_050,
    appOrUrl: 'http://127.0.0.1:4190/debug.html',
    eventType: 'error_shown',
    summary: 'API 요청 실패 (503 Service Unavailable)',
    evidence: ['uia-err:abc123'],
    status: 'observed',
  })

  assert.equal(mediaEvt.source, 'media')
  assert.equal(deskEvt.source, 'desktop_uia')

  // User corrects media interpretation — original stays `superseded` with preserved evidence
  const corrected = ledger.correctEvent(mediaEvt.eventId, {
    summary: '해설 | 수비수 | 오프사이드 트랩으로 슈팅 무효',
    evidence: ['user-note-1'],
    wallMs: 15_000,
  })
  assert.equal(mediaEvt.status, 'superseded')
  assert.equal(mediaEvt.supersededBy, corrected.eventId)
  assert.ok(corrected.evidence.includes('frame-12'))
  assert.ok(corrected.evidence.includes('user-note-1'))

  // Default query excludes superseded record and post-rewind future media events
  const activeAfterRewind = ledger.queryEvents({
    playbackGen: 2,
    curPosMs: 10_000,
  })
  assert.equal(activeAfterRewind.some(e => e.eventId === mediaEvt.eventId), false)
  assert.equal(activeAfterRewind.some(e => e.eventId === corrected.eventId), false)
  assert.equal(activeAfterRewind.some(e => e.eventId === deskEvt.eventId), true)

  // Task memory preserves previous search intent so follow-up can diverge without repeating
  const step = ledger.recordTaskStep({
    goal: '503 원인 조사',
    tool: 'web_search',
    reason: '백엔드 타임아웃 확인',
    args: { query: 'nginx 503 upstream timeout' },
    result: 'keepalive timeout 불일치 문서 3건 확인',
    nextStep: '다른 방향(커넥션 풀 고갈) 검색',
    evidence: ['search:1'],
    wallMs: 16_000,
  })
  assert.equal(step.tool, 'web_search')
  assert.match(ledger.formatRecentTaskMemory(2), /keepalive timeout/)
})

test('Phase 1 DEC-02: observation decouples from dialogue/grace, tracks pending spans, and logs browser+sports events', () => {
  const engine = new EpisodeEngine({ beatIntervalMs: 10_000, postCutSettleMs: 3_500 })
  const t0 = 1_000_000
  engine.syncMedia({
    app: 'chrome',
    title: '챔피언스리그 8강 하이라이트',
    url: 'https://www.youtube.com/watch?v=ucl2026',
    positionMs: 30_000,
    durationMs: 600_000,
    playbackStatus: 'playing',
  }, t0)
  engine.ingestVisualTick({
    lastEncodedMs: t0 + 5_000,
    captureStale: false,
    sceneCut: false,
    motionEnergy: 22,
    tileMaxScore: 0.2,
  }, t0 + 5_000)

  // First beat observed cleanly
  assert.equal(engine.shouldObserveBeat(t0 + 5_000, { allowConcurrentObserve: true }).allow, true)
  engine.ingestBeat('중계석 | 캐스터 | 전반 30분 코너킥 상황 설명', {
    mediaPosMs: 30_000,
    newestFrameMs: t0 + 5_000,
    frameIds: [101, 102],
    spanStartMs: t0,
    spanEndMs: t0 + 5_000,
    sentAtMs: t0 + 5_100,
    interpretedAtMs: t0 + 6_200,
    nowMs: t0 + 6_200,
  })

  // Advance frames while user is actively chatting & inside 5s post-chat grace
  engine.inAnswerTurn = true
  engine.lastUserTurnAtMs = t0 + 18_000
  engine.ingestVisualTick({
    lastEncodedMs: t0 + 20_000,
    captureStale: false,
    sceneCut: false,
    motionEnergy: 25,
    tileMaxScore: 0.25,
  }, t0 + 20_000)

  // Single-slot local mode defers observation AND opens a pending span (no silent drop!)
  const localCheck = engine.shouldObserveBeat(t0 + 20_000, { allowConcurrentObserve: false })
  assert.equal(localCheck.allow, false)
  assert.equal(localCheck.reason, 'in_answer_turn')
  assert.ok(engine.ledger.activePendingSpan(1))

  // Remote/concurrent mode keeps observing while suppressing proactive speech output during grace!
  const concCheck = engine.shouldObserveBeat(t0 + 20_000, { allowConcurrentObserve: true })
  assert.equal(concCheck.allow, true)
  assert.equal(concCheck.reason, 'catchup_pending_span')
  const prep = engine.prepareBeatObservation(t0 + 20_000, { allowSpeak: true })
  assert.equal(prep.allowSpeak, false) // speech output still yields during post-chat grace!
  assert.equal(prep.sinceFrameMs, t0 + 5_000)

  // Gap detection surfaces explicitly in EventLedger and resolves pending span
  engine.ingestBeat('페널티박스 | 골키퍼 | 선방 직후 역습 전개', {
    mediaPosMs: 45_000,
    newestFrameMs: t0 + 20_000,
    frameIds: [120, 125],
    spanStartMs: t0 + 12_000,
    spanEndMs: t0 + 20_000,
    gapDetected: true,
    sentAtMs: t0 + 20_100,
    interpretedAtMs: t0 + 21_400,
    nowMs: t0 + 21_400,
  })
  assert.equal(engine.ledger.activePendingSpan(1), null)
  assert.equal(engine.ledger.summaryStats().gapCount, 1)

  // Browser debugging error enters the same ledger tagged strictly as `desktop_uia`
  engine.ingestDesktopSnapshot({
    observedAtMs: t0 + 22_000,
    isMediaPlaybackUrl: false,
    url: 'http://127.0.0.1:4190/p1_browser_error_fixture.html',
    activeTarget: { hwnd: 2222, title: '로컬 디버그 콘솔', exe: 'chrome' },
    errors: [{ fingerprint: 'fp-503', category: 'http_network', summary: '503 Service Unavailable' }],
    interactiveControls: [],
  }, t0 + 22_000)
  const deskEvents = engine.ledger.queryEvents({ sources: ['desktop_uia'] })
  assert.equal(deskEvents.length, 1)
  assert.match(deskEvents[0].summary, /503 Service Unavailable/)
  assert.ok(deskEvents[0].evidence.includes('uia-err:fp-503'))
})
