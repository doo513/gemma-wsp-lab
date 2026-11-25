import { BufferTarget, EncodedPacket, EncodedVideoPacketSource, Output, WebMOutputFormat } from 'mediabunny'
import { LiveObserver } from './live-observer.mjs'

const BLOCK_MS = 2000
const FRAME_MS = 250
const MAX_CAPTURE_GAP_MS = 850
const RETENTION_MS = 30_000
const MAX_BYTES = 12 * 1024 * 1024

// Each block starts with a VP8 keyframe. Adjacent blocks can be remuxed together
// without re-encoding, so a busy observer can catch up on the original timeline.
export class VideoBlocks {
  constructor(onGap = () => {}, ringOnly = false) {
    this.blocks = []
    this.bytes = 0
    this.onGap = onGap
    this.ringOnly = ringOnly
  }

  add(block) {
    block.status = this.ringOnly ? 'buffered' : 'pending'
    this.blocks.push(block)
    this.bytes += block.bytes
    this.prune(block.end)
  }

  prune(now) {
    while (this.blocks.length && (now - this.blocks[0].start > RETENTION_MS || this.bytes > MAX_BYTES)) {
      const old = this.blocks.shift()
      this.bytes -= old.bytes
      if (old.status === 'pending') this.onGap(old.start, old.end)
    }
  }

  get pending() { return this.blocks.filter(block => block.status === 'pending') }

  around(at, scope) {
    const index = this.blocks.findIndex(block => block.scope === scope && block.start <= at && at < block.end)
    if (index < 0) return null
    const current = this.blocks[index], before = this.blocks[index - 1]
    const blocks = before?.scope === scope && before.end === current.start && current.end - before.start <= 4500
      ? [before, current] : [current]
    return { blocks, start: blocks[0].start, end: current.end, scope,
      frames: blocks.reduce((n, block) => n + block.packets.length, 0) }
  }

  repeatsPreviousPixels(batch) {
    const previous = this.lastObserved
    if (previous?.hash == null || previous.scope !== batch.scope || previous.end > batch.start ||
        batch.uniformHash !== previous.hash) return false
    // A live read can jump over queued history. Prove continuity over those captured blocks too.
    let until = previous.end
    for (const block of this.blocks) {
      if (block.start < previous.end || block.start >= batch.start) continue
      if (block.scope !== previous.scope || block.start !== until ||
          !block.packets.every(item => item.hash === previous.hash)) return false
      until = block.end
    }
    return until === batch.start
  }

  take(now, liveComments = false) {
    this.prune(now)
    const [first, ...later] = this.pending.filter(block => !block.retryAt || now >= block.retryAt)
    if (!first) return null
    let group = [first]
    for (const next of later) {
      if (first.compact || next.compact || group.length >= 4 || next.retryGroup !== first.retryGroup ||
          next.start !== group.at(-1).end || next.scope !== first.scope || next.end - first.start > 9500) break
      group.push(next)
    }
    // If a FIFO review would begin on old footage, let one short current block use the input lane.
    // Give the following turn back to the chronological queue; the raw backlog stays in the ring.
    const latest = later.at(-1)
    const refresh = liveComments && !this.oweHistory && latest && !latest.retried &&
      latest.end > group.at(-1).end && now - group.at(-1).end > 3500
    if (refresh) group = [latest]
    this.oweHistory = Boolean(refresh)
    const head = group[0]
    for (const block of group) block.status = 'inflight'
    const hash = head.packets[0]?.hash
    const uniformHash = hash != null && group.every(block => block.packets.every(item => item.hash === hash)) ? hash : null
    const epoch = head.packets[0]?.visualEpoch
    const steady = epoch != null && this.lastObserved?.epoch === epoch && this.lastObserved.scope === head.scope &&
      group.every(block => block.packets.every(item => item.visualEpoch === epoch))
    return { blocks: group, uniformHash, steady, historical: group.at(-1).end < (this.lastObserved?.end ?? 0),
      compact: Boolean(head.compact), scope: head.scope, start: head.start, end: group.at(-1).end,
      frames: group.reduce((count, block) => count + block.packets.length, 0) }
  }

  reduceContext(batch) {
    if (batch.compact) return false
    for (const block of batch.blocks) {
      if (!this.blocks.includes(block)) {
        this.onGap(block.start, block.end)
        block.status = 'failed'
      } else {
        block.status = 'pending'
        block.compact = true
        block.retried = true
        block.retryAt = 0
      }
    }
    return true
  }

  finish(batch, success, now = Date.now()) {
    if (success && (!this.lastObserved || this.lastObserved.end < batch.end)) {
      const last = batch.blocks.at(-1).packets.at(-1)
      this.lastObserved = { scope: batch.scope, end: batch.end, hash: last?.hash, epoch: last?.visualEpoch }
    }
    for (const block of batch.blocks) {
      if (block.status !== 'inflight') continue
      if (success) block.status = 'done'
      else if (!block.retried && this.blocks.includes(block)) {
        block.retried = true
        block.retryAt = now + BLOCK_MS + FRAME_MS
        block.retryGroup = batch.start
        block.status = 'pending'
      } else {
        block.status = 'failed'
        this.onGap(block.start, block.end)
      }
    }
  }
}

export class LiveVideo {
  constructor(onReady, onGap, onError) {
    this.onReady = onReady
    this.onGap = onGap
    this.onError = onError
    this.queue = new VideoBlocks(onGap, true)
    this.observer = new LiveObserver(onGap)
    this.canvas = document.createElement('canvas')
    this.closed = false
    this.lastAt = 0
    this.frameHashes = new Map()
    this.visualEpoch = 0
  }

  capture(source, width, height, at, scope, samplePixels) {
    if (this.closed || this.error || at - this.lastAt < FRAME_MS - 20) return
    try {
      if (this.lastAt && at - this.lastAt > MAX_CAPTURE_GAP_MS) {
        this.interrupt(at)
      }
      if (!this.encoder) this.startEncoder(width, height, at, scope)
      if (this.encoder.encodeQueueSize > 2) return
      this.context.drawImage(source, 0, 0, this.canvas.width, this.canvas.height)
      const keyFrame = !this.keyAt || at - this.keyAt >= BLOCK_MS
      const timestamp = (at - this.origin) * 1000
      const data = this.context.getImageData(0, 0, this.canvas.width, this.canvas.height).data
      const pixels = new Uint32Array(data.buffer, data.byteOffset, data.byteLength / 4)
      let hash = 2166136261
      for (let i = 0; i < pixels.length; i++) hash = Math.imul(hash ^ pixels[i], 16777619)
      if (this.frameHashes.size >= 16) this.frameHashes.delete(this.frameHashes.keys().next().value)
      if (samplePixels) {
        let changed = 0
        const ref = this.referenceSample
        if (ref) for (let i = 0; i < samplePixels.length; i += 4) {
          const diff = Math.abs(samplePixels[i] - ref[i]) + Math.abs(samplePixels[i+1] - ref[i+1]) + Math.abs(samplePixels[i+2] - ref[i+2])
          if (diff > 36 && ++changed > 12) break
        }
        if (!ref || changed > 12) { this.referenceSample = samplePixels; this.visualEpoch++ }
      }
      this.frameHashes.set(timestamp, { hash: hash >>> 0, visualEpoch: samplePixels ? this.visualEpoch : undefined })
      const frame = new VideoFrame(this.canvas, { timestamp, duration: FRAME_MS * 1000 })
      try { this.encoder.encode(frame, { keyFrame }) } finally { frame.close() }
      if (keyFrame) this.keyAt = at
      this.lastAt = at
    } catch (error) {
      this.fail(error)
    }
  }

  startEncoder(width, height, at, scope) {
    if (!globalThis.VideoEncoder) throw Error('이 WebView에서 영상 인코더를 사용할 수 없습니다.')
    const scale = Math.min(1, 960 / width, 540 / height)
    this.canvas.width = Math.max(2, Math.round(width * scale / 2) * 2)
    this.canvas.height = Math.max(2, Math.round(height * scale / 2) * 2)
    this.context = this.canvas.getContext('2d', { alpha: false, willReadFrequently: true })
    this.origin = at
    this.keyAt = 0
    const encoder = new VideoEncoder({
      output: (chunk, meta) => {
        if (this.closed || this.encoder !== encoder) return
        const at = Math.round(chunk.timestamp / 1000) + this.origin
        if (meta?.decoderConfig) this.decoderConfig = meta.decoderConfig
        if (chunk.type === 'key' && (!this.building || at - this.building.start >= BLOCK_MS - FRAME_MS)) {
          this.seal(at)
          this.building = { start: at, scope, packets: [], bytes: 0, config: this.decoderConfig }
        }
        if (!this.building) return
        const packet = EncodedPacket.fromEncodedChunk(chunk)
        const fingerprint = this.frameHashes.get(chunk.timestamp)
        this.frameHashes.delete(chunk.timestamp)
        this.building.packets.push({ at, packet, ...fingerprint })
        this.building.bytes += chunk.byteLength
      },
      error: error => { if (this.encoder === encoder) this.fail(error) },
    })
    this.encoder = encoder
    encoder.configure({ codec: 'vp8', width: this.canvas.width, height: this.canvas.height,
      framerate: 1000 / FRAME_MS, bitrate: 850_000, latencyMode: 'realtime' })
  }

  seal(end) {
    const block = this.building
    this.building = null
    if (!block?.packets.length) return
    block.end = end
    this.queue.add(block)
    this.onReady()
  }

  interrupt(until = this.lastAt) {
    const last = this.building?.packets.at(-1)?.at
    if (last != null) this.seal(last + 1)
    if (this.lastAt) this.onGap(this.lastAt, Math.max(this.lastAt, until))
    this.observer.reset()
    this.closeEncoder()
    this.lastAt = 0
  }

  closeEncoder() {
    const encoder = this.encoder
    this.encoder = null
    if (encoder && encoder.state !== 'closed') encoder.close()
    this.building = null
    this.decoderConfig = null
    this.frameHashes.clear()
    this.referenceSample = null
  }

  fail(error) {
    this.error = String(error)
    this.closeEncoder()
    this.onError(this.error)
  }

  close() {
    this.closed = true
    this.closeEncoder()
    this.queue.blocks.length = 0
    this.queue.bytes = 0
    this.observer.reset()
  }
}

export async function videoInput(batch) {
  const output = new Output({ format: new WebMOutputFormat(), target: new BufferTarget() })
  const video = new EncodedVideoPacketSource('vp8')
  output.addVideoTrack(video)
  await output.start()
  try {
    for (const block of batch.blocks) {
      for (const [index, item] of block.packets.entries()) {
        const end = block.packets[index + 1]?.at ?? block.end
        const packet = item.packet.clone({ timestamp: (item.at - batch.start) / 1000,
          duration: Math.max(1, end - item.at) / 1000 })
        await video.add(packet, index === 0 ? { decoderConfig: block.config } : undefined)
      }
    }
    await output.finalize()
  } catch (error) {
    await output.cancel().catch(() => {})
    throw error
  }
  const blob = new Blob([output.target.buffer], { type: 'video/webm' })
  const data = await new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(reader.result)
    reader.onerror = () => reject(reader.error)
    reader.readAsDataURL(blob)
  })
  return { type: 'input_video', input_video: { data } }
}
