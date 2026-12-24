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
    getImageData(_x,_y,w,h) { return {data:new Uint8ClampedArray(w*h*4)} },
  }
  let live=false
  const video = {isConnected:true,classList:{contains:()=>true},
    closest:sel=>sel==='.html5-video-player'?{querySelector:()=>live?{getClientRects:()=>[{}]}:null}:null,
    getBoundingClientRect:()=>({width:960,height:540}),duration:100, currentTime:30, readyState:4, videoWidth:960,videoHeight:540,
    addEventListener(){},removeEventListener(){},paused:false}
  const playerVideos=[video]
  const window = {addEventListener(){},removeEventListener(){}}
  const document = {
    title:'[LIVE] 뉴스 다시보기 - YouTube', body:{},
    createElement:()=>({getContext:()=>ctx,toDataURL:()=> 'data:image/jpeg;base64,abc'}),
    querySelector:sel=>sel==='#movie_player'?{querySelectorAll:()=>playerVideos}:null,
    querySelectorAll:()=>[],
  }
  const chrome = {runtime:{onMessage:{addListener(fn){onMessage=fn}},
    async sendMessage(message){if(message.packet) packets.push(message.packet)}}}
  const context=vm.createContext({
    performance,crypto,
    window,document,chrome,URL,getComputedStyle:()=>({}),location:new URL('https://www.youtube.com/watch?v=demo'),
    setInterval(fn,delay){intervals.push({fn,delay})},clearInterval(){},setTimeout(){},clearTimeout(){},
    MutationObserver:class {observe(){} disconnect(){}},
  })
  for (const file of ['media-source','frame-provider','content']) {
    vm.runInContext(readFileSync(new URL('../extension/'+file+'.js',import.meta.url),'utf8'),context)
  }
  const send = payload=>onMessage(payload,{},async()=>{})
  send({command:'start_capture'})
  const tick = intervals.find(i=>i.delay===1000).fn
  return {video,playerVideos,setLive:value=>{live=value},tick,send,packets,drawCount:()=>draws,images:()=>packets.filter(p=>p.type==='video_frame')}
}

test('an approved revisit restores the player and never broadcasts the temporary position',async()=>{
  for (const paused of [false,true]) {
    const p=player(),v=p.video
    let t=v.currentTime, seeked, moves=[]
    Object.assign(v,{paused,seekable:{length:1,start:()=>2,end:()=>100},
      play(){v.paused=false}, pause(){v.paused=true},
      addEventListener(kind,fn){if(kind==='seeked')seeked=fn}})
    Object.defineProperty(v,'currentTime',{get:()=>t,set:x=>{
      t=x;moves.push(t);p.tick();queueMicrotask(seeked)
    }})
    for (const [i,when] of [1200,35000,10000].entries()) {
      p.send({command:'request_frame',requestId:'shot-'+i,videoId:'demo',reviewAtMs:when})
      await new Promise(setImmediate)
    }
    assert.deepEqual(moves,[10,30])
    assert.equal(v.paused,paused)
    assert.equal(p.images().length,1)
    assert.equal(p.images()[0].mediaPosMs,10000)
    assert.equal(p.images()[0].requestId,'shot-2')
    assert.equal(p.packets.some(x=>x.type==='media_state' && x.positionMs===10000),false)
  }
})

test('request-only VOD never samples even luma on ordinary ticks; wrong video ID is ignored; one request draws once',async()=>{
  const p=player()
  p.video.duration=NaN
  p.tick()
  p.video.duration=200
  p.tick()
  p.send({command:'request_frame',videoId:'other',requestId:'shot-a'})
  assert.equal(p.drawCount(),0)
  p.video.paused=true
  p.send({command:'request_frame',videoId:'demo',requestId:'shot-b'})
  await new Promise(setImmediate)
  p.tick()
  assert.equal(p.images().length,1)
  assert.equal(p.images()[0].requestId,'shot-b')
})

test('live player emits a fresh frame, switching back to VOD stops the timer from reading pixels',async()=>{
  const p=player()
  p.video.duration=Infinity
  p.tick()
  assert.equal(p.drawCount(),0,'unknown duration alone does not authorize pixels')
  p.setLive(true)
  p.tick()
  await new Promise(setImmediate)
  const count=p.drawCount()
  assert.ok(count>0)
  assert.equal(p.images().length,1)
  p.setLive(false)
  p.video.duration=650
  p.tick()
  assert.equal(p.drawCount(),count)
})

test('missing player is distinct from a real time of zero and a hidden old player is ignored',async()=>{
  const p=player()
  p.video.getBoundingClientRect=()=>({width:0,height:0})
  p.tick()
  assert.equal(p.packets.at(-1).playerReady,false)
  assert.equal(p.packets.at(-1).paused,true)
  const current={...p.video,currentTime:0,getBoundingClientRect:()=>({width:700,height:500})}
  p.playerVideos.push(current)
  p.tick()
  assert.equal(p.packets.at(-1).playerReady,true)
  assert.equal(p.packets.at(-1).positionMs,0)
  assert.equal(p.packets.at(-1).paused,false)
  current.currentTime=12
  p.send({command:'request_frame',videoId:'demo',requestId:'shot-c'})
  await new Promise(setImmediate)
  assert.equal(p.images()[0].mediaPosMs,12000)
})

test('an enabled VOD can emit an opening sample, never reads while paused or after revocation',async()=>{
  const p=player()
  p.send({command:'start_capture',shareId:'s',adaptiveVod:true})
  p.tick()
  await new Promise(setImmediate)
  assert.equal(p.images().length,1)
  assert.equal(p.images()[0].selection,'opening')
  assert.equal(p.images()[0].adaptiveSample,true)
  assert.equal(p.images()[0].requestId,'')
  const n=p.drawCount()
  p.video.paused=true
  p.video.currentTime+=1
  p.tick()
  assert.equal(p.drawCount(),n)
  p.send({command:'vod_policy',shareId:'s',enabled:false})
  p.video.paused=false
  p.tick()
  assert.equal(p.drawCount(),n)
})

test('a protected video cannot enter the automatic sample or request pathways',async()=>{
  const p=player()
  p.video.mediaKeys={}
  p.send({command:'start_capture',shareId:'s',adaptiveVod:true,cropAllowed:true})
  p.tick()
  p.send({command:'request_frame',videoId:'demo',requestId:'protected'})
  await new Promise(setImmediate)
  assert.equal(p.drawCount(),0)
  assert.equal(p.images().length,0)
  assert.ok(p.packets.some(msg=>msg.type==='frame_error'))
})
