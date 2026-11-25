import assert from 'node:assert/strict'
import test from 'node:test'
import { AppSound } from '../web/app-sound.js'
import { ScreenSharingSession } from '../web/screen-sharing.js'

const source = { scope: 'app', window: 101, pid: 2401, title: '공유 테스트' }

function fakeAudio() {
  const calls = []
  const sound = new AppSound(async (name, args) => {
    calls.push([name, args])
    if (name === 'app_transcript') return { status: '연결됨', records: [], completed: [] }
  }, () => {})
  return { sound, calls }
}

test('audio needs a chosen scope, and adding Whisper does not start a new capture', async () => {
  const { sound, calls } = fakeAudio()
  await assert.rejects(sound.start({ window: 0, pid: 0 }), /대상을 선택/)
  assert.equal(calls.length, 0)
  await sound.start(source)
  const token = sound.token
  try {
    assert.deepEqual(await Promise.all([sound.enableTranscription(token), sound.enableTranscription(token)]), [true, true])
    assert.equal(sound.token, token)
    assert.deepEqual(sound.source, source)
    assert.equal(sound.liveAudioEnabled, false)
    assert.equal(calls.filter(([name]) => name === 'start_app_audio').length, 1)
    assert.equal(calls.find(([name]) => name === 'start_app_audio')[1].pid, source.pid)
    assert.equal(calls.filter(([name]) => name === 'enable_audio_transcription').length, 1)
  } finally {
    await sound.stop()
  }
  assert.deepEqual(calls.at(-1), ['stop_app_audio', { token }])
  assert.equal(await sound.enableTranscription(token), false)
})

test('stopping audio during fallback prevents a late response from restarting observation', async () => {
  let resolveEnable
  const calls = []
  const sound = new AppSound(async (name, args) => {
    calls.push([name, args])
    if (name === 'enable_audio_transcription') return new Promise(resolve => { resolveEnable = resolve })
  }, () => {})
  await sound.start(source)
  const token = sound.token
  const fallback = sound.enableTranscription(token)
  await Promise.resolve()
  const stopped = sound.stop()
  assert.equal(sound.token, null)
  resolveEnable()
  await stopped
  assert.equal(await fallback, false)
  assert.equal(sound.whisperEnabled, false)
  assert.equal(calls.some(([name]) => name === 'app_transcript'), false)
  assert.deepEqual(calls.at(-1), ['stop_app_audio', { token }])
})

globalThis.document = { createElement: () => ({}) }

test('a minimized window waits, while a closed window stops capture and its audio cleanup', async () => {
  const seen = []
  let isClosed = false
  const session = new ScreenSharingSession(async (name, args) => {
    seen.push([name, args])
    throw isClosed
      ? { code: 'closed', message: '공유 대상 창이 닫혔습니다.' }
      : { code: 'unavailable', message: '창을 복원해 주세요.' }
  }, () => {})
  session.active = true
  session.sessionToken = 'selected-window'
  session.windowSource = source
  session.lastWindowHash = 'old'
  let cleaned = 0
  session.onCaptureStop = async () => { cleaned += 1 }

  await session.captureFrame()
  assert.equal(session.state.status, 'delayed')
  assert.equal(cleaned, 0)
  isClosed = true
  await session.captureFrame()
  assert.equal(seen[1][1].lastHash, null, 'a restored, unchanged window must also be recaptured')
  assert.deepEqual(seen[1][1], { window: source.window, pid: source.pid, lastHash: null })
  assert.equal(cleaned, 1)
  assert.equal(session.state.status, 'stopped')
  assert.equal(session.sessionToken, null)
  await session.captureFrame(true)
  assert.equal(seen.length, 2)
})

test('a late capture error cannot stop a different share', async () => {
  let rejectCapture
  const session = new ScreenSharingSession(() => new Promise((_, reject) => { rejectCapture = reject }), () => {})
  session.active = true
  session.sessionToken = 'old'
  session.windowSource = source
  const capture = session.captureFrame()
  await session.stop()
  session.active = true
  session.sessionToken = 'new'
  session.windowSource = { ...source, window: 202, pid: 2402 }
  rejectCapture({ code: 'closed', message: 'old window closed' })
  await capture
  assert.equal(session.sessionToken, 'new')
  assert.equal(session.active, true)
  await session.stop()
})
