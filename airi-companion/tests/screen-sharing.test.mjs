import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import test from 'node:test'

const source = (await readFile(new URL('../web/screen-sharing.js', import.meta.url), 'utf8'))
  .replace("from './media-time.mjs'", 'from ' + JSON.stringify(new URL('../web/media-time.mjs', import.meta.url).href))
  .replace("from './screen-motion.mjs'", 'from ' + JSON.stringify(new URL('../web/screen-motion.mjs', import.meta.url).href))
  .replace("from './live-video.mjs'", 'from ' + JSON.stringify(new URL('../web/live-video.mjs', import.meta.url).href))
  .replace("from './visual-importance.mjs'", 'from ' + JSON.stringify(new URL('../web/visual-importance.mjs', import.meta.url).href))
  .replace(/^import decisionWasmLoaderUrl from .+$/m, "const decisionWasmLoaderUrl = 'test-decision-wasm-loader.js'")
  .replace(/^import decisionWasmBinaryUrl from .+$/m, "const decisionWasmBinaryUrl = 'test-decision-wasm-binary.wasm'")
const { ScreenSharingSession, regionFromPreview } = await import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`)

test('player selection respects preview letterboxing and either drag direction', () => {
  const bounds = { left: 40, top: 30, width: 320, height: 240 }
  assert.deepEqual(regionFromPreview(bounds, 640, 240, { x: 280, y: 180 }, { x: 120, y: 120 }),
    { x: 0.25, y: 0.25, w: 0.5, h: 0.5 })
  assert.equal(regionFromPreview(bounds, 640, 240, { x: 50, y: 35 }, { x: 200, y: 50 }), null)
})

function mockCanvas() {
  const context = {
    drawImage() {},
    fillRect() {},
    fillText() {},
    getImageData(_x, _y, width, height) {
      const data = new Uint8ClampedArray(width * height * 4)
      for (let index = 0; index < data.length; index += 4) {
        data[index] = 20
        data[index + 1] = 40
        data[index + 2] = 60
        data[index + 3] = 255
      }
      return { data }
    },
  }
  return {
    width: 0,
    height: 0,
    getContext: () => context,
    toDataURL: () => 'data:image/jpeg;base64,AAAA',
  }
}

globalThis.document = { createElement: () => mockCanvas() }

test('captures before model readiness and encodes an unchanged scene only on explicit submission', async () => {
  globalThis.HTMLMediaElement = { HAVE_CURRENT_DATA: 2 }
  const calls = []
  const session = new ScreenSharingSession(async command => calls.push(command), () => {})
  session.active = true
  session.modelsReady = false
  session.video = { readyState: 2, videoWidth: 800, videoHeight: 450 }
  let encodes = 0
  session.canvas.toDataURL = () => { encodes++; return 'data:image/jpeg;base64,AAAA' }
  await session.captureFrame()
  await session.captureFrame()
  assert.equal(session.state.status, 'preparing')
  assert.equal(encodes, 1)
  const submitted = await session.captureFrame(true)
  assert.equal(encodes, 2)
  assert.ok(submitted.image)
  assert.deepEqual(calls, [])
})

test('uses the submitted frame even when a later frame is already available', async () => {
  const session = new ScreenSharingSession(async () => [], () => {})
  const frame = { id: 'A', capturedAt: 100, image: 'A' }
  session.frames = [{ id: 'B', capturedAt: 200, image: 'B' }]
  session.keyFrames = [...session.frames]
  const evidence = await session.selectEvidence('지금 화면', frame)
  assert.deepEqual(evidence.frames.map(item => item.id), ['A'])
})

test('continues frame capture while foreground question inference is active', async () => {
  globalThis.HTMLMediaElement = { HAVE_CURRENT_DATA: 2 }
  const calls = []
  const session = new ScreenSharingSession(async (...args) => calls.push(args), () => {})
  session.active = true
  session.sessionToken = 'session-a'
  session.foregroundBusy = true
  session.video = {
    readyState: 2,
    videoWidth: 800,
    videoHeight: 450,
  }

  await session.captureFrame()

  assert.equal(session.frames.length, 1)
  assert.equal(session.pendingEmbeddingFrame, null)
  assert.equal(session.pendingDecisionFrames, null)
  assert.deepEqual(calls, [])
})

test('publishes importance from an in-flight embedding while the foreground is busy', async () => {
  let releaseEmbedding
  const session = new ScreenSharingSession(async (command) => {
    assert.equal(command, 'embed_screen_evidence')
    return new Promise(resolve => { releaseEmbedding = resolve })
  }, () => {})
  session.active = true
  session.sessionToken = 'session-a'
  session.embeddingReady = true
  session.memorySearchEnabled = true
  let result
  session.onFrameImportance = (frame, scores) => { result = { id: frame.id, scores } }
  session.pendingEmbeddingFrame = {
    id: 'frame-a',
    capturedAt: Date.now(),
    image: 'data:image/jpeg;base64,AAAA',
    changedPixels: 0,
    importanceScope: session.importance.scope,
  }

  const background = session.drainBackgroundWork()
  session.setForegroundBusy(true)
  await Promise.resolve()

  assert.equal(session.inferenceBusy, true)
  releaseEmbedding([0.25])
  await background

  assert.equal(session.inferenceBusy, false)
  assert.deepEqual(result, { id: 'frame-a', scores: { scene: 0, content: 0 } })
})

test('selects the newest frame and semantically matching keyframes with nearby observations', async () => {
  const queryVector = new Array(768).fill(0)
  queryVector[0] = 1
  const session = new ScreenSharingSession(async (command, args) => {
    assert.equal(command, 'embed_screen_evidence')
    assert.match(args.input[0].content[0].text, /^task: retrieval.query/)
    return queryVector
  }, () => {})
  const now = Date.now()
  const matching = { id: 'match', capturedAt: now - 60_000, image: 'data:image/jpeg;base64,AAAA', vector: queryVector }
  const unrelated = { id: 'other', capturedAt: now - 90_000, image: 'data:image/jpeg;base64,AAAA', vector: [...queryVector].reverse() }
  const latest = { id: 'latest', capturedAt: now, image: 'data:image/jpeg;base64,AAAA', vector: null }
  session.keyFrames = [matching, unrelated]
  session.frames = [latest]
  session.observations = [
    { frameId: 'match', capturedAt: matching.capturedAt, scene: 'video', activity: 'transition', needsAnalysis: true, confidence: 0.9 },
    { frameId: 'latest', capturedAt: latest.capturedAt, scene: 'video', activity: 'movement', needsAnalysis: false, confidence: 0.8 },
    { frameId: 'unselected', capturedAt: now - 300_000, scene: 'unknown', activity: 'still', needsAnalysis: false, confidence: 0.2 },
  ]

  const evidence = await session.selectEvidence('what happened at the scene change?')

  assert.deepEqual(evidence.frames.map(frame => frame.id), ['other', 'match', 'latest'])
  assert.deepEqual(evidence.observations.map(item => item.frameId), ['match', 'latest'])
})

test('retains keyframes only within the configured compressed-image budget', () => {
  const session = new ScreenSharingSession(async () => {}, () => {})
  session.maxKeyFrameBytes = 6
  for (const id of ['one', 'two', 'three']) {
    session.rememberKeyFrame(
      { id, capturedAt: Date.now(), image: 'data:image/jpeg;base64,AAAA', vector: null },
      { needsAnalysis: true, activity: 'movement' },
    )
  }

  assert.equal(session.keyFrameBytes, 6)
  assert.deepEqual(session.keyFrames.map(frame => frame.id), ['two', 'three'])
})

test('clears frames, vectors, keyframes, and observations when the session stops', async () => {
  const session = new ScreenSharingSession(async () => false, () => {})
  session.active = true
  session.sessionToken = 'session-a'
  session.frames = [{ id: 'recent' }]
  session.keyFrames = [{ id: 'important', keyFrameBytes: 3 }]
  session.keyFrameBytes = 3
  session.observations = [{ frameId: 'important' }]

  await session.stop()

  assert.equal(session.active, false)
  assert.equal(session.sessionToken, null)
  assert.deepEqual(session.frames, [])
  assert.deepEqual(session.keyFrames, [])
  assert.deepEqual(session.observations, [])
  assert.equal(session.keyFrameBytes, 0)
})

test('chat readiness does not wait for embedding, and stopping discards a late startup', async () => {
  const oldDocument = globalThis.document
  const oldDevices = Object.getOwnPropertyDescriptor(navigator, 'mediaDevices')
  const calls = []
  let finishEmbedding
  const embedding = new Promise(resolve => { finishEmbedding = resolve })
  const track = { addEventListener() {}, stop() {} }
  const stream = { getTracks: () => [track], getVideoTracks: () => [track] }
  Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: { getDisplayMedia: async () => stream } })
  globalThis.document = { createElement: tag => tag === 'video' ? { play: async () => {} } : mockCanvas() }
  const session = new ScreenSharingSession(command => {
    calls.push(command)
    return command === 'start_embedding_server' ? embedding : Promise.resolve()
  }, () => {})
  try {
    assert.equal(await Promise.race([session.start({}, async () => {}), new Promise(resolve => setTimeout(() => resolve(false), 250))]), true)
    assert.equal(session.state.status, 'sharing')
    assert.equal(session.embeddingReady, false)
    const stopped = session.stop()
    finishEmbedding(true)
    await stopped
    assert.equal(session.state.status, 'stopped')
    assert.equal(session.embeddingReady, false)
    assert.deepEqual(calls, ['start_embedding_server', 'stop_embedding_server'])
  } finally {
    finishEmbedding(true)
    if (session.active) await session.stop()
    globalThis.document = oldDocument
    if (oldDevices) Object.defineProperty(navigator, 'mediaDevices', oldDevices)
    else delete navigator.mediaDevices
  }
})

test('frameNear selects the captured frame closest to a speech utterance timestamp', () => {
  const session = new ScreenSharingSession(async () => {}, () => {})
  session.frames = [
    { id: 'f1', capturedAt: 1000, image: 'img1' },
    { id: 'f2', capturedAt: 3200, image: 'img2' },
    { id: 'f3', capturedAt: 6500, image: 'img3' },
  ]
  assert.equal(session.frameNear(3000).id, 'f2')
  assert.equal(session.frameNear(6200).id, 'f3')
})

test('only loads the embedding server while older-scene search is enabled', async () => {
  const oldDocument = globalThis.document
  const oldDevices = Object.getOwnPropertyDescriptor(navigator, 'mediaDevices')
  const calls = []
  const track = { addEventListener() {}, stop() {} }
  const stream = { getTracks: () => [track], getVideoTracks: () => [track] }
  Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: { getDisplayMedia: async () => stream } })
  globalThis.document = { createElement: tag => tag === 'video' ? { play: async () => {} } : mockCanvas() }
  const session = new ScreenSharingSession(async command => { calls.push(command) }, () => {})
  session.memorySearchEnabled = false
  try {
    await session.start({}, async () => {})
    assert.deepEqual(calls, [])
    await session.setMemorySearchEnabled(true)
    assert.deepEqual(calls, ['start_embedding_server'])
    await session.setMemorySearchEnabled(false)
    assert.deepEqual(calls, ['start_embedding_server', 'stop_embedding_server'])
    await session.stop()
    assert.deepEqual(calls, ['start_embedding_server', 'stop_embedding_server'])
  } finally {
    if (session.active) await session.stop()
    globalThis.document = oldDocument
    if (oldDevices) Object.defineProperty(navigator, 'mediaDevices', oldDevices)
    else delete navigator.mediaDevices
  }
})
