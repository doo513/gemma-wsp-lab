'use strict'

// Site-neutral discovery and source identity. Never export a src, blob URL,
// signed query or the body of the embedding page to the native process.
;(() => {
  if (globalThis.AiriMedia) return
  const isYoutube = url => /^(?:www\.|m\.)?youtube\.com$/i.test(url.hostname)
  const ms = value => Math.max(0, Math.round(value * 1000))
  const candidates = root => {
    const found = []
    const seen = new Set()
    function scan(doc, nested) {
      if (!doc || seen.has(doc)) return
      seen.add(doc)
      for (const v of doc.querySelectorAll('video')) found.push({v,nested})
      for (const frame of doc.querySelectorAll('iframe')) {
        if (!frame.getClientRects().length) continue
        try { scan(frame.contentDocument, true) } catch {}
      }
      // Shadow roots aren't reachable from querySelectorAll on the parent.
      for (const host of doc.querySelectorAll('*')) {
        if (host.shadowRoot) scan(host.shadowRoot, nested)
      }
    }
    scan(root, false)
    return found
  }

  class MediaSourceTracker {
    constructor() {
      this.current = null
      this.chosen = null
      this.source = null
      this.id = ''
      this.probe = null
      this.pool = []
      this.dirty = true
      this.lastScan = 0
      this.blocked = new WeakSet()
    }

    choose(target) {
      if (target?.localName === 'video') this.chosen = target
    }

    find(root, now) {
      if (this.dirty || now - this.lastScan > 5000 || !this.current?.isConnected) {
        this.pool = candidates(root)
        this.lastScan = now
        this.dirty = false
      }
      let best = null, bestScore = -1
      for (const {v,nested} of this.pool) {
        if (!v.isConnected || v.ended) continue
        const doc = v.ownerDocument
        if (!doc.defaultView || (nested && !doc.defaultView.frameElement?.isConnected)) continue
        const pip = doc.pictureInPictureElement === v
        const full = doc.fullscreenElement?.contains(v)
        const box = v.getBoundingClientRect()
        const style = doc.defaultView.getComputedStyle(v)
        if (!pip && (style.display === 'none' || style.visibility === 'hidden' ||
            style.opacity === '0' || box.width < 2 || box.height < 2)) continue
        const area = Math.max(0, Math.min(box.right,doc.defaultView.innerWidth)-Math.max(box.left,0)) *
          Math.max(0, Math.min(box.bottom,doc.defaultView.innerHeight)-Math.max(box.top,0))
        const score = (pip || full ? 128 : 0) + (v === this.chosen ? 64 : 0) +
          (v.readyState >= 2 && v.videoWidth ? 16 : 0) + (!v.paused ? 8 : 0) +
          (v === this.current ? 4 : 0) + (area > 0 ? 2 : 0) + Math.min(1,area/2000000)
        if (score > bestScore) { best = v; bestScore = score }
      }
      return best
    }

    identify(v, youtubeId) {
      if (!v) return ''
      const src = v.srcObject || v.currentSrc || v.getAttribute?.('src') || v
      // Source identity is scoped to a document. Replacing a node with the
      // same URL at the same position is common during resolution changes.
      const changed = src !== this.source || (v !== this.current &&
        (!this.current || this.current.isConnected || Math.abs(this.lastTime - v.currentTime) > 3))
      if (changed || youtubeId && youtubeId !== this.id) {
        this.id = youtubeId || 'web-' + crypto.randomUUID()
        this.source = src
        this.probe = null
      }
      this.current = v
      this.lastTime = v.currentTime
      return this.id
    }

    live(v, mode, badge, now) {
      if (!v || v.readyState < 1 || v.ended) return false
      if (mode !== 'auto') return mode === 'live'
      if (badge) return true
      if (v.srcObject?.getVideoTracks?.().some(t => t.readyState === 'live') &&
          !Number.isFinite(v.duration)) return true
      const ranges = v.seekable
      if (!ranges?.length) return false
      const end = ranges.end(ranges.length-1), start = ranges.start(0)
      const prev = this.probe
      if (!prev || end < prev.end - 2) {
        this.probe = {start,end,now,live:false}
        return false
      }
      if (now - prev.now >= 2500) {
        const growing = end > prev.end + 0.5
        // Infinity alone also occurs on some unbounded recordings. Never
        // switch because of a title, a missing cue, or a growing buffer.
        const moving = growing && (start > prev.start + 0.5 || v.duration === Infinity)
        if (moving) prev.lastMove = now
        prev.live = moving || (prev.live && now-prev.lastMove < 20000)
        if (growing) Object.assign(prev,{now,start,end})
      }
      return prev.live
    }

    activeText(v) {
      const tracks = Array.from(v?.textTracks || [])
      const read = track => Array.from(track?.activeCues || []).filter(c=>c.startTime<=v.currentTime && c.endTime>v.currentTime)
      const lines=tracks.filter(t=>['subtitles','captions'].includes(t.kind) && t.mode!=='disabled')
      const sub = lines.find(t=>t.mode==='showing') || lines[0]
      const clean = cue => (cue?.text || '').replace(/<[^>]+>/g,'').replace(/\s+/g,' ').trim()
      const cues = read(sub)
      return {text:cues.map(clean).join(' ').slice(0,600),start:cues.length?ms(cues[0].startTime):0,
        end:cues.length===1&&Number.isFinite(cues[0].endTime)?ms(cues[0].endTime):null,
        chapter:clean(read(tracks.find(t=>t.kind==='chapters'))[0]).slice(0,120)}
    }
  }
  globalThis.AiriMedia = {isYoutube, MediaSourceTracker}
})()
