/*
Adapted from the AIRI screen motion tracker.

MIT License

Copyright (c) 2024-PRESENT Neko Ayaka

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/

/** Measures changed RGB pixels; it cannot distinguish object motion from camera motion or a cut. */
function changeFraction(first, last) {
  if (!first.length || first.length !== last.length || first.length % 4 !== 0)
    throw new Error('Screen change comparison requires equally sized RGBA images')
  let changed = 0
  for (let index = 0; index < first.length; index += 4) {
    const delta = (Math.abs(first[index] - last[index]) + Math.abs(first[index + 1] - last[index + 1]) + Math.abs(first[index + 2] - last[index + 2])) / 3
    if (delta > 20)
      changed++
  }
  return changed / (first.length / 4)
}

/** Sparse bidirectional block flow on small CPU images, independent of model inference. */
export class ScreenMotionTracker {
  previous
  gray

  reset() {
    this.previous = undefined
    this.gray = undefined
  }

  update(frame) {
    if (frame.width < 32 || frame.height < 32 || frame.data.length !== frame.width * frame.height * 4)
      throw new Error('Motion tracking requires a complete RGBA image at least 32 pixels wide and high')
    const gray = grayscale(frame.data)
    const previous = this.previous
    const oldGray = this.gray
    this.previous = { ...frame, data: frame.data.slice() }
    this.gray = gray
    const elapsed = previous ? frame.capturedAt - previous.capturedAt : 0
    const result = {
      kind: 'warming',
      direction: 'unknown',
      vectorX: 0,
      vectorY: 0,
      changedFraction: 0,
      quality: 0,
      globalMotion: false,
      frameDeltaMs: elapsed,
      measuredAt: frame.capturedAt,
    }
    if (!previous || !oldGray || previous.width !== frame.width || previous.height !== frame.height)
      return result
    if (elapsed <= 0 || elapsed > 1000)
      return { ...result, kind: 'gap' }
    result.changedFraction = changeFraction(previous.data, frame.data)
    if (result.changedFraction < 0.0005)
      return { ...result, kind: 'still', direction: 'none', quality: 1 }

    const vectors = []
    let textured = 0
    let accepted = 0
    let totalChange = 0
    for (let i = 0; i < gray.length; i++)
      totalChange += Math.abs(gray[i] - oldGray[i])

    // A search margin keeps both patches valid during the forward and reverse checks.
    const margin = 14
    const stride = Math.max(8, Math.round(Math.min(frame.width / 16, frame.height / 9)))
    for (let y = margin; y < frame.height - margin; y += stride) {
      for (let x = margin; x < frame.width - margin; x += stride) {
        if (variance(oldGray, frame.width, x, y) < 45)
          continue
        textured++
        if (patchError(oldGray, gray, frame.width, x, y, 0, 0) <= 3) {
          accepted++
          continue
        }
        const forward = findMatch(oldGray, gray, frame.width, x, y)
        if (forward.error > 24 || forward.uniqueness < 0.75)
          continue
        const reverse = findMatch(gray, oldGray, frame.width, x + forward.dx, y + forward.dy)
        if (reverse.uniqueness < 0.75 || Math.hypot(forward.dx + reverse.dx, forward.dy + reverse.dy) > 1)
          continue
        accepted++
        if (Math.hypot(forward.dx, forward.dy) >= 1)
          vectors.push({ ...forward, x, y })
      }
    }
    const matchRatio = accepted / Math.max(1, textured)
    if (result.changedFraction > 0.65 && totalChange / gray.length > 25 && (matchRatio < 0.3 || vectors.length < 2))
      return { ...result, kind: 'cut', direction: 'unknown', quality: Math.max(1 - matchRatio, result.changedFraction) }
    if (vectors.length < 2) {
      if (elapsed < 180) {
        this.previous = previous
        this.gray = oldGray
      }
      return { ...result, kind: 'uncertain', quality: matchRatio }
    }

    const dx = median(vectors.map(vector => vector.dx))
    const dy = median(vectors.map(vector => vector.dy))
    const coherent = vectors.filter(vector => Math.hypot(vector.dx - dx, vector.dy - dy) <= 3).length / vectors.length
    const quality = vectors.reduce((sum, vector) => sum + Math.max(0, 1 - vector.error / 24), 0) / vectors.length
    if (elapsed < 180 && quality < 0.75 && Math.hypot(dx, dy) < 2) {
      this.previous = previous
      this.gray = oldGray
      return { ...result, kind: 'uncertain', quality }
    }
    const coverageX = (Math.max(...vectors.map(vector => vector.x)) - Math.min(...vectors.map(vector => vector.x))) / frame.width
    const coverageY = (Math.max(...vectors.map(vector => vector.y)) - Math.min(...vectors.map(vector => vector.y))) / frame.height
    return {
      ...result,
      kind: 'motion',
      direction: coherent >= 0.6 ? direction(dx, dy) : 'mixed',
      vectorX: coherent >= 0.6 ? dx / frame.width : 0,
      vectorY: coherent >= 0.6 ? dy / frame.height : 0,
      quality: quality * Math.min(1, vectors.length / 3),
      globalMotion: vectors.length / Math.max(1, textured) >= 0.65 && coherent >= 0.75 && coverageX * coverageY > 0.3,
    }
  }
}

function grayscale(rgba) {
  const gray = new Uint8Array(rgba.length / 4)
  for (let i = 0; i < gray.length; i++)
    gray[i] = (rgba[i * 4] * 77 + rgba[i * 4 + 1] * 150 + rgba[i * 4 + 2] * 29) >> 8
  return gray
}

function variance(gray, width, x, y) {
  let sum = 0
  let squares = 0
  for (let py = -3; py < 3; py++) {
    for (let px = -3; px < 3; px++) {
      const value = gray[(y + py) * width + x + px]
      sum += value
      squares += value * value
    }
  }
  return squares / 36 - (sum / 36) ** 2
}

function patchError(first, last, width, x, y, dx, dy) {
  let sum = 0
  for (let py = -3; py < 3; py++) {
    const offset = (y + py) * width + x
    const next = (y + py + dy) * width + x + dx
    for (let px = -3; px < 3; px++)
      sum += Math.abs(first[offset + px] - last[next + px])
  }
  return sum / 36
}

function findMatch(first, last, width, x, y) {
  let best = { dx: 0, dy: 0, error: Infinity, uniqueness: 0 }
  let bestScore = Infinity
  let secondScore = Infinity
  for (let dy = -10; dy <= 10; dy++) {
    for (let dx = -10; dx <= 10; dx++) {
      if (x + dx < 3 || x + dx >= width - 3 || y + dy < 3 || y + dy >= first.length / width - 3)
        continue
      const error = patchError(first, last, width, x, y, dx, dy)
      const score = error + 0.01 * (dx * dx + dy * dy)
      if (score < bestScore) {
        secondScore = bestScore
        best = { dx, dy, error, uniqueness: 0 }
        bestScore = score
      }
      else if (score < secondScore) {
        secondScore = score
      }
    }
  }
  return { ...best, uniqueness: secondScore - bestScore }
}

function median(values) {
  values.sort((a, b) => a - b)
  return values[Math.floor(values.length / 2)]
}

function direction(dx, dy) {
  if (Math.abs(dx) >= Math.abs(dy) * 1.8)
    return dx > 0 ? 'right' : 'left'
  if (Math.abs(dy) >= Math.abs(dx) * 1.8)
    return dy > 0 ? 'down' : 'up'
  if (dy < 0)
    return dx < 0 ? 'up-left' : 'up-right'
  return dx < 0 ? 'down-left' : 'down-right'
}
