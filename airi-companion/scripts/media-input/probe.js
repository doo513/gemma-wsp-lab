// Runs on a locally generated, silent test pattern. No network media sources.
async ({samples,foreign}) => {
  const video = document.querySelector('video')
  const frame = () => new Promise(resolve => video.requestVideoFrameCallback((now, meta) => resolve(meta)))
  const now = () => performance.now()
  const bounded = (task, ms=7000) => Promise.race([task, new Promise((_, reject) =>
    setTimeout(() => reject(Error('deadline')), ms))])
  const once = (target,event) => new Promise(resolve => target.addEventListener(event,resolve,{once:true}))
  const mode = {direct:new AiriFrames.FrameProvider(), canvas:new AiriFrames.FrameProvider()}
  const result = {samples:[], mediaStreamProcessor:typeof MediaStreamTrackProcessor, mse:'unsupported'}
  video.src = '/clip.mp4'
  video.muted = true
  await bounded(video.play())
  const read = async (method,meta) => {
    const t = now()
    const packet = await mode[method].read(video,{metadata:meta, direct:method==='direct'})
    const total = Math.round(1000*(now()-t))
    const {jpeg,...attrs} = packet
    const bytes = new Uint8Array(jpeg)
    const legacy = new Blob([JSON.stringify({...attrs,jpegBase64:AiriFrames.base64(bytes)})]).size
    const binary = AiriFrames.envelope(packet).size
    if (bytes[0]!==255 || bytes[1]!==216 || bytes.at(-1)!==217) throw Error('JPEG')
    return {path:packet.provider,totalUs:total,acquireUs:packet.acquireUs,drawUs:packet.drawUs,
      encodeUs:packet.encodeUs,legacy,binary,selectedMs:packet.mediaPosMs,frameMs:packet.frameMs,pts:packet.presentedMs}
  }
  const startStats=video.getVideoPlaybackQuality?.()
  for(let i=-3;i<samples;i++) {
    const order=i%2?['canvas','direct']:['direct','canvas']
    const row={}
    // Separate presentation intervals, alternating order. Encoding must not
    // overlap the other path's timing. Use the exact same JPEG for byte counts.
    for (const method of order) {
      const meta=await bounded(frame())
      if(method==='direct') row.playerMs=Math.round(video.currentTime*1000)
      row[method]=await read(method,meta)
    }
    if(typeof VideoFrame==='function'){
      const f=new VideoFrame(video)
      try{
        row.format=f.format
        row.raw=f.allocationSize()
        const buffer=new Uint8Array(row.raw)
        const t=now()
        await f.copyTo(buffer)
        row.copyUs=Math.round((now()-t)*1000)
      } catch(e) { row.copyError=e.name } finally { f.close() }
    }
    if(i>=0) result.samples.push(row)
  }
  if(startStats){
    const end=video.getVideoPlaybackQuality()
    result.decoded=end.totalVideoFrames-startStats.totalVideoFrames
    result.dropped=end.droppedVideoFrames-startStats.droppedVideoFrames
  }
  if(video.captureStream && typeof MediaStreamTrackProcessor==='function'){
    const stream=video.captureStream()
    let reader
    try {
      reader=new MediaStreamTrackProcessor({track:stream.getVideoTracks()[0]}).readable.getReader()
      const data=await bounded(reader.read(),1500)
      result.streamFrame=data.value?.displayWidth
      data.value?.close()
    } catch(e) {result.streamError=e.name}
    finally { reader?.cancel().catch(()=>{}); stream.getTracks().forEach(t=>t.stop()) }
  }
  video.pause()
  result.paused=(await mode.direct.read(video)).provider
  const mime = 'video/mp4; codecs="avc1.42C01F"'
  if (globalThis.MediaSource?.isTypeSupported(mime)){
    try{
      const src = new MediaSource()
      const url=URL.createObjectURL(src)
      video.src=url
      await bounded(once(src,'sourceopen'))
      const buf=src.addSourceBuffer(mime)
      const done=once(buf,'updateend')
      buf.appendBuffer(await (await fetch('/clip.mp4')).arrayBuffer())
      await bounded(done)
      src.endOfStream()
      await bounded(video.play())
      result.mse=(await mode.direct.read(video,{metadata:await bounded(frame())})).provider
      video.pause()
      URL.revokeObjectURL(url)
    }catch(e){result.mse=e.name}
  }
  video.src=foreign+'/clip.mp4'
  try{
    await bounded(video.play())
    await bounded(frame())
    await mode.direct.read(video)
    result.crossOrigin='pixels_read'
  }catch(e){result.crossOrigin=e.name}
  video.pause()
  return result
}
