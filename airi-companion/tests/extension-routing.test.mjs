import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import vm from 'node:vm'

// Run the shipped content script on a small player DOM, no network or real page.
function player() {
  const packets = []
  const intervals = []
  let onMessage, draws = 0
  const ctx = {
    drawImage() { draws++ },
    getImageData() { return {data:new Uint8ClampedArray(16*9*4)} },
  }
  const video = {duration:100, currentTime:30, readyState:4, videoWidth:960,videoHeight:540,
    addEventListener(){},removeEventListener(){},paused:false}
  const window = {addEventListener(){}}
  const document = {
    title:'[LIVE] 뉴스 다시보기 - YouTube', body:{},
    createElement:()=>({getContext:()=>ctx,toDataURL:()=> 'data:image/jpeg;base64,abc'}),
    querySelector:sel=>sel==='video.html5-main-video'?video:null,
    querySelectorAll:()=>[],
  }
  const chrome = {runtime:{onMessage:{addListener(fn){onMessage=fn}},
    async sendMessage(message){if(message.packet) packets.push(message.packet)}}}
  const content = readFileSync(new URL('../extension/content.js',import.meta.url),'utf8')
  vm.runInNewContext(content, {
    window,document,chrome,URL,location:new URL('https://www.youtube.com/watch?v=demo'),
    setInterval(fn,delay){intervals.push({fn,delay})},clearInterval(){},setTimeout(){},clearTimeout(){},
    MutationObserver:class {observe(){} disconnect(){}},
  })
  const send = payload=>onMessage(payload,{},()=>{})
  send({command:'start_capture'})
  const tick = intervals.find(i=>i.delay===1000).fn
  return {video,tick,send,packets,drawCount:()=>draws,images:()=>packets.filter(p=>p.type==='video_frame')}
}

test('VOD never samples even luma on ordinary ticks; wrong video ID is ignored; one request draws once',()=>{
  const p=player()
  p.video.duration=NaN
  p.tick()
  p.video.duration=200
  p.tick()
  p.send({command:'request_frame',videoId:'other',requestId:'shot-a'})
  assert.equal(p.drawCount(),0)
  p.video.paused=true
  p.send({command:'request_frame',videoId:'demo',requestId:'shot-b'})
  p.tick()
  assert.equal(p.images().length,1)
  assert.equal(p.images()[0].requestId,'shot-b')
})

test('live player emits a fresh frame, switching back to VOD stops the timer from reading pixels',()=>{
  const p=player()
  p.video.duration=Infinity
  p.tick()
  const count=p.drawCount()
  assert.ok(count>0)
  assert.equal(p.images().length,1)
  p.video.duration=650
  p.tick()
  assert.equal(p.drawCount(),count)
})
