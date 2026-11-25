import assert from 'node:assert/strict'
import test from 'node:test'
import { audioSample, currentSample, freshForComment, liveInputs, questionFrames } from '../web/media-time.mjs'
import { SceneTimeline } from '../web/scene-timeline.mjs'

function sample(at, id, changedPixels = 0) {
  return { at, frame: { id, capturedAt: at, image: id, changedPixels } }
}
const clip = (startMs, endMs) => ({ startMs, endMs, wavBase64: 'wav' })

test('a late observation has time for a comment while its source scene still applies', () => {
  const before = sample(1000, 'A')
  assert.equal(freshForComment([before], 1000, 6600), false)
  assert.equal(freshForComment([before], 1000, 7900, 6600), true)
  assert.equal(freshForComment([before, sample(7200, 'B', 0.8)], 1000, 7900, 6600), false)
  assert.equal(freshForComment([before], 1000, 12700, 6600), false)
  assert.equal(freshForComment([before], 1000, 16100, 15700), false)
})

test('a completed utterance on shot A stays with A after a cut to shot B', () => {
  const a = sample(3100, 'A'), b = sample(5350, 'B', 0.8)
  const samples = [a, { ...a, at: 4800 }, b]
  for (const audio of [clip(100, 5050), clip(3000, 5050)]) {
    const plan = liveInputs(samples, audio, 5500)
    assert.equal(plan.view, b)
    assert.equal(plan.audio, null)
    assert.equal(plan.deferred.view.frame, a.frame)
  }
  assert.equal(freshForComment(samples, 5050, 5200), true)
  assert.equal(freshForComment(samples, 5050, 5500), false)
  assert.equal(freshForComment(samples, 5500, 10000), false)
})

test('a speech excerpt can span a cut while the new shot stays current', () => {
  const a = sample(1150, 'A'), b = sample(2300, 'B', 0.9)
  const samples = [a, b, { ...b, at: 2500 }]
  const audio = clip(500, 2400)
  const plan = liveInputs(samples, audio, 2500)
  assert.equal(plan.audio, audio)
  assert.equal(plan.view.frame, b.frame)
  assert.ok(plan.crossedCut)
  assert.equal(audioSample(samples, audio), a)
})

test('in a moving shot live perception uses the newest sampled position', () => {
  const early = sample(1900, 'left'), recent = sample(3050, 'right', 0.12)
  const audio = clip(1200, 2980)
  const plan = liveInputs([early, recent], audio, 3120)
  assert.equal(plan.audio, audio)
  assert.equal(plan.view, recent)
  assert.equal(audioSample([early, recent], audio), early)
})

test('a missing contemporary frame permits audio-only perception and overdue transcripts stay historical', () => {
  const a = sample(1000, 'A')
  const audio = clip(1500, 2700)
  const plan = liveInputs([a], audio, 2800)
  assert.equal(plan.audio, audio)
  assert.equal(plan.view, null)
  const long = clip(100, 6000)
  assert.equal(liveInputs([], long, 6200, Infinity).audio, long)
  assert.equal(liveInputs([], long, 8100, Infinity).audio, null)
})

test('question freezes the current image, pairs dialogue by time and emits a repeated image only once', () => {
  const a = sample(1000, 'A'), b = sample(3100, 'B', 1), c = sample(3800, 'C', 1)
  const samples = [a, { ...a, at: 2200 }, b, c]
  const current = currentSample(samples, 3500)
  const earlier = audioSample(samples, clip(800, 2300))
  const frames = questionFrames(current, earlier, [c.frame, a.frame])
  assert.deepEqual(frames.map(item => item.frame.id), ['A', 'B'])
  assert.equal(questionFrames(current, earlier, [sample(850, 'older').frame], 2).length, 2)
  assert.equal(frames.at(-1).roles[0].at, 3100)
  const same = questionFrames({ ...a, at: 2200 }, a)
  assert.equal(same.length, 1)
  assert.deepEqual(same[0].roles.map(x => x.at), [2200, 1000])
  assert.equal(currentSample(samples, 7000), null)
})

test('archiving one utterance preserves other evidence until its own revision completes', () => {
  const book = new SceneTimeline()
  const a = sample(12000, 'A')
  const first = clip(12100, 13000), second = clip(14000, 15200)
  book.frame(null, a.frame)
  book.retainAudio(first, a)
  const row = book.rows[0], old = book.archiveSnapshot(row)
  book.retainAudio(second, null)
  book.retainAudio(clip(14100, 15100), null)
  assert.equal(row.audio.length, 2)
  assert.equal(book.commit(row, old.revision, 'stale', old.audio), false)
  const current = book.archiveSnapshot(row)
  assert.ok(book.commit(row, current.revision, '첫 대사', current.audio))
  assert.equal(row.audio[0].clip, second)
  assert.ok(row.pending && row.frames.length)
  const last = book.archiveSnapshot(row)
  assert.ok(book.commit(row, last.revision, '두 대사', last.audio))
  assert.equal(row.pending, false)
  book.forgetAudio()
  assert.equal(row.note, '')
})

test('incompatible or over-budget audio becomes a visible gap and releases raw samples', () => {
  const book = new SceneTimeline()
  book.retainAudio(clip(6100, 7000), null)
  const row = book.rows[0], before = book.archiveSnapshot(row)
  book.retireNativeAudio()
  assert.ok(row.gap && !row.pending && !row.audio.length)
  assert.equal(book.commit(row, before.revision, 'old', before.audio), false)
  assert.equal(book.dropped, 1)
  book.retainAudio({ ...clip(12100, 14000), wavBase64: 'a'.repeat(12 * 1024 * 1024 + 1) }, null)
  assert.ok(book.rows.at(-1).gap && !book.rows.at(-1).audio.length)
})
