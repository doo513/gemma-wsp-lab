'use strict'

// Shared by the extension and the local browser probe. No extension APIs here.
;(() => {
  if (globalThis.AiriFrames) return
  const clock = () => performance.now()
  function base64(bytes) {
    let text = ''
    for (let i = 0; i < bytes.length; i += 32768) {
      text += String.fromCharCode(...bytes.subarray(i, i + 32768))
    }
    return btoa(text)
  }

  // A frame contains at most one JPEG. Only the metadata is JSON encoded.
  function envelope(packet) {
    const {jpeg, ...fields} = packet
    const json = new TextEncoder().encode(JSON.stringify(fields))
    if (json.byteLength > 4096 || !jpeg?.byteLength || jpeg.byteLength > 2100000) throw new RangeError('frame size')
    const header = new Uint8Array([65, 73, 82, 50, 0, 0, 0, 0])
    new DataView(header.buffer).setUint32(4, json.byteLength)
    return new Blob([header, json, jpeg])
  }

  // Compare small RGB tiles against the last *sent* image. Local contrast
  // preserves a changed counter or pointer that barely shifts the global mean.
  // Color is retained because two states may have similar luma.
  // Local maxima with dark surrounds, normalized to the whole picture.
  // These are measurements. Identity and meaning stay with the observer.
  function points(rgb) {
    if(rgb.length!==96*54*4) return []
    const values=new Uint8Array(96*54)
    for(let i=0;i<values.length;i++)values[i]=(rgb[i*4]*77+rgb[i*4+1]*150+rgb[i*4+2]*29)>>8
    const found=[]
    for(let y=4;y<50;y++) for(let x=4;x<92;x++){
      const i=y*96+x
      if(values[i]<202)continue
      const edge=[-388,-384,-380,-4,4,380,384,388].map(n=>values[i+n]).sort((a,b)=>a-b)
      if(values[i]-edge[5]<98)continue
      let high=0
      for(let j=-1;j<=1;j++)for(let k=-1;k<=1;k++)high+=+(values[i+j*96+k]>168)
      if(high<2 || found.some(p=>Math.hypot(p[0]-x,p[1]-y)<4))continue
      found.push([x,y,values[i],values[i]-edge[5]])
      if(found.length>6)return []
    }
    return found.map(([x,y,v,d])=>[Math.round(x*100/96),Math.round(y*100/54),v,d])
  }

  class SceneSampler {
    constructor() {
      this.reset()
    }
    reset() {
      this.reference = this.previous = null
      this.sent = -Infinity
      this.canvas = null
      this.lastChange = -Infinity
    }
    difference(a,b) {
      let total=0, peak=0
      const tiles=new Float32Array(8*5)
      for(let p=0;p<48*30;p++){
        const i=p*4
        const delta=(Math.abs(a[i]-b[i])+Math.abs(a[i+1]-b[i+1])+Math.abs(a[i+2]-b[i+2]))/3
        total+=delta
        const tile=Math.floor(p/288)*8+Math.floor((p%48)/6)
        tiles[tile]+=delta
        peak=Math.max(peak,tiles[tile])
      }
      return {mean:total/1440,peak:peak/36}
    }
    select(rgb,now) {
      const previous=this.previous
      this.previous=rgb
      if (!this.reference) return this.accept(rgb,now,'opening')
      const delta=this.difference(rgb,this.reference)
      const step=this.difference(rgb,previous)
      const change=step.mean>=4 || step.peak>=12
      const moving=now-this.lastChange<900
      if(change) this.lastChange=now
      const elapsed=now-this.sent
      if(elapsed<1000 || (delta.mean<3 && delta.peak<11)) return null
      // Continuous motion gets a slower cadence. Keep the first distinct
      // transition after a hold, and retain the settled result of a transition.
      if (moving && elapsed<4000) return null
      return this.accept(rgb,now,delta.mean>=18?'cut':moving?'motion':'change')
    }
    accept(rgb,now,reason){
      this.sent=now
      this.reference=rgb
      return reason
    }
    // On a uniform surround, estimate ONE compact contrasting region.
    // Do not guess a semantic label, or a location for mixed backgrounds.
    region() {
      const rgb=this.reference
      if(!rgb) return null
      const border=[]
      for(let i=0;i<1440;i++) {
        if (i<48 || i>=1392 || i%48===0 || i%48===47) border.push(i*4)
      }
      const bg=[0,1,2].map(c=>border.map(p=>rgb[p+c]).sort((a,b)=>a-b)[border.length>>1])
      const diff=p=>Math.max(...bg.map((v,c)=>Math.abs(rgb[p+c]-v)))
      if (border.some(p=>diff(p)>28)) return null
      let left=48,right=0,top=30,bottom=0,total=0
      const mask=new Uint8Array(1440)
      for(let i=0;i<1440;i++) {
        if(diff(i*4)<54) continue
        const x=i%48, y=Math.floor(i/48)
        left=Math.min(left,x);right=Math.max(right,x)
        top=Math.min(top,y);bottom=Math.max(bottom,y)
        mask[i]=1
        total++
      }
      const w=right-left+1,h=bottom-top+1
      if(total<16 || total>504 || total<w*h*0.65 || w>30 || h>20) return null
      const queue=[mask.indexOf(1)]
      mask[queue[0]]=0
      for(let i=0;i<queue.length;i++){
        const n=queue[i]
        for(const j of [n-48,n+48,n-1,n+1]) if(mask[j]){mask[j]=0;queue.push(j)}
      }
      if(queue.length!==total) return null
      return [Math.round(100*(left+w/2)/48),Math.round(100*(top+h/2)/30),
              Math.round(100*w/48),Math.round(100*h/30)]
    }
    read(source,now) {
      if(!this.canvas){
        this.canvas=document.createElement('canvas')
        this.canvas.width=48
        this.canvas.height=30
      }
      const ctx=this.canvas.getContext('2d',{willReadFrequently:true})
      ctx.drawImage(source,0,0,48,30)
      return this.select(ctx.getImageData(0,0,48,30).data,now)
    }
  }

  class FrameProvider {
    constructor() {
      this.reset()
    }

    reset() {
      // A tainted canvas must never be reused on the next source.
      this.canvas = this.diff = this.luma = null
      this.scenes = new SceneSampler()
      this.lastSent = -Infinity
      this.pointCanvas=null
      this.lastPoints=[]
    }

    sample(source) {
      const canvas = this.diff ||= document.createElement('canvas')
      if (canvas.width !== 16 || canvas.height !== 9) { canvas.width = 16; canvas.height = 9 }
      const ctx = canvas.getContext('2d', {willReadFrequently:true})
      ctx.drawImage(source, 0, 0, 16, 9)
      const pixels = ctx.getImageData(0, 0, 16, 9).data
      const prev = this.luma
      const next = new Uint8Array(144)
      let difference = 0
      for (let i = 0; i < next.length; i++) {
        const p = i * 4
        next[i] = (77 * pixels[p] + 150 * pixels[p+1] + 29 * pixels[p+2]) >> 8
        if (prev) difference += Math.abs(prev[i] - next[i])
      }
      this.luma = next
      return prev ? difference / next.length : 255
    }

    async read(video, {live=false, adaptive=false, metadata=null, direct=true, region=null, binary=true} = {}) {
      if (video.mediaKeys) throw new DOMException('Encrypted media', 'NotAllowedError')
      if (video.readyState < 2 || !video.videoWidth || !video.videoHeight) throw new Error('not_ready')
      const wallMs = Date.now()
      const start = clock()
      let frame
      if (direct && typeof VideoFrame === 'function') {
        try {
          // Keep the decoder's timestamp; never overwrite it with the requested time.
          frame = new VideoFrame(video)
        } catch (err) {
          if (err.name === 'SecurityError' || err.name === 'NotAllowedError') throw err
          // Older engines may expose VideoFrame without this constructor overload.
        }
      }
      const acquireMs = clock() - start
      const source = frame || video
      const frameUs = Number.isSafeInteger(frame?.timestamp) ? frame.timestamp : null
      const frameMs = frame && Number.isFinite(frame.timestamp) ? Math.round(frame.timestamp / 1000) : null
      const presentedMs = Number.isFinite(metadata?.mediaTime) ? Math.round(metadata.mediaTime * 1000) : null
      const current = Number.isFinite(video.currentTime) ? Math.round(video.currentTime * 1000) : null
      // Keep frameMs for diagnostics. Some decoders return a constant 0.
      const mediaPosMs = presentedMs ?? current
      let canvas, width, height, sceneCut = false, reason, spots=[], localChange=false
      try {
        if(adaptive) {
          const thumb=this.pointCanvas ||= document.createElement('canvas')
          if(thumb.width!==96 || thumb.height!==54){thumb.width=96;thumb.height=54}
          const ctx=thumb.getContext('2d',{willReadFrequently:true})
          ctx.drawImage(source,0,0,96,54)
          spots=points(ctx.getImageData(0,0,96,54).data)
          localChange=(spots.length!==this.lastPoints.length ||
            spots.some(([x,y])=>!this.lastPoints.some(([a,b])=>Math.hypot(a-x,b-y)<4))) &&
            Math.max(spots.length,this.lastPoints.length)<=3
        }
        if (adaptive) {
          reason=this.scenes.read(source,start)
          if (!reason && localChange && start-this.lastSent>=1100 && start-this.scenes.lastChange>900) {
            reason=this.scenes.accept(this.scenes.previous,start,'change')
          }
          if (!reason) return null
          this.lastPoints=spots
          sceneCut=reason==='cut' || reason==='opening'
        }
        if (live && !region) {
          const motion = this.sample(source)
          sceneCut = motion >= 18
          if (motion < 2.2 && start - this.lastSent < 4000) return null
        }
        const vw = region?.w ?? video.videoWidth
        const vh = region?.h ?? video.videoHeight
        const scale = Math.min(1, 1024 / Math.max(vw, vh))
        width = Math.max(1, Math.round(vw * scale))
        height = Math.max(1, Math.round(vh * scale))
        canvas = this.canvas ||= document.createElement('canvas')
        if (canvas.width !== width || canvas.height !== height) {
          canvas.width = width
          canvas.height = height
        }
        const ctx = canvas.getContext('2d')
        if (region) ctx.drawImage(source, region.x, region.y, vw, vh, 0, 0, width, height)
        else ctx.drawImage(source, 0, 0, width, height)
      } finally {
        frame?.close()
      }
      const encodeStart = clock()
      const packet = {type:'video_frame', wallMs, mediaPosMs:mediaPosMs==null ? null : Math.max(0, mediaPosMs),
        playerMs:current,frameUs,
        width, height, sceneCut, frameMs, presentedMs, provider:region?'tab_crop':frame?'video_frame':'canvas',
        trigger:metadata?'rvfc':'sample', acquireUs:Math.round(acquireMs*1000),
        drawUs:Math.round((encodeStart-start-acquireMs)*1000)}
      if (adaptive) {
        packet.adaptiveSample=true
        packet.selection=reason
        packet.regions=spots
        const regionHint=this.scenes.region()
        if(regionHint) packet.regionHint=regionHint
      }
      if (canvas.toBlob) {
        const blob = await new Promise(resolve => canvas.toBlob(resolve, 'image/jpeg', 0.78))
        if (!blob || blob.type !== 'image/jpeg' || !blob.size) throw new Error('encode_failed')
        const buffer = await blob.arrayBuffer()
        if (binary) packet.jpeg = buffer
        else packet.jpegBase64 = base64(new Uint8Array(buffer))
      } else {
        packet.jpegBase64 = canvas.toDataURL('image/jpeg', 0.78).split(',')[1]
      }
      packet.encodeUs = Math.round((clock()-encodeStart)*1000)
      this.lastSent = start
      return packet
    }
  }
  globalThis.AiriFrames = {FrameProvider, SceneSampler, envelope, base64, points}
})()
