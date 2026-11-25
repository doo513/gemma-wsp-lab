const WINDOW_MS = 6000

export function visualSequence(view, frames, anchor, limit = 3) {
  const target = { frame: view.frame, at: view.at }
  const window = [...frames, anchor].filter(frame => frame && frame.importanceScope === view.frame.importanceScope &&
    frame.capturedAt < view.at && frame.capturedAt >= view.at - WINDOW_MS && frame.image)
    .sort((a, b) => a.capturedAt - b.capturedAt)
  const eligible = [...new Map(window.map(frame => [frame.id, frame])).values()]
  const distinct = [...new Map(eligible.filter(frame => frame.image !== view.frame.image)
    .map(frame => [frame.image, frame])).values()].sort((a, b) => a.capturedAt - b.capturedAt)
  const first = distinct[0]
  const middle = limit > 2 && distinct.slice(1).reduce((best, frame) => {
    if (!best || (frame.changedPixels || 0) > (best.changedPixels || 0)) return frame
    return best
  }, null)
  const selected = [first, middle].filter(Boolean).map(frame => ({ frame, at: frame.capturedAt }))
  const ids = new Set([...selected.map(item => item.frame.id), target.frame.id])
  return { samples: [...selected, target], skipped: eligible.filter(frame => frame.id !== target.frame.id && !ids.has(frame.id)).length }
}

export function visualSequenceParts(samples) {
  return samples.flatMap(({ frame, at }, index) => [
    { type: 'text', text: `[시각순 프레임 ${index}] ${new Date(at).toISOString()}` },
    { type: 'image_url', image_url: { url: frame.image } },
  ])
}
