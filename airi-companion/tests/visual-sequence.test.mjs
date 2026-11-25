import assert from 'node:assert/strict'
import test from 'node:test'
import { visualSequence, visualSequenceParts } from '../web/visual-sequence.mjs'

test('frames are bounded by the target clock, scope, and concurrent image budget', () => {
  const scope = Symbol()
  const make = (id, capturedAt, changedPixels = 0, importanceScope = scope) =>
    ({ id, capturedAt, image: id, changedPixels, importanceScope })
  const earlier = make('earlier', 6500)
  const middle = make('middle', 8000, 0.7)
  const newest = make('target', 10000)
  const view = { frame: newest, at: 10000 }
  const frames = [
    make('old', 3900), make('other-tab', 5900, 1, Symbol()), middle,
    earlier, make('after-target', 10500), make('small-change', 7500, 0.03), newest,
  ]
  const clip = visualSequence(view, frames, earlier)
  assert.deepEqual(clip.samples.map(item => item.frame.id), ['earlier', 'middle', 'target'])
  assert.equal(clip.skipped, 1)
  assert.deepEqual(visualSequenceParts(clip.samples).filter(part => part.type === 'image_url')
    .map(part => part.image_url.url), ['earlier', 'middle', 'target'])
  assert.deepEqual(visualSequence(view, frames, earlier, 2).samples.map(item => item.frame.id),
    ['earlier', 'target'])
})
