import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import vm from 'node:vm'

// Run the shipped content script on a small player DOM, no network or real page.
function player() {
  const packets = []
  const intervals = []
  const timers=new Map()
  const observers=new Map()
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
    setInterval(fn,delay){intervals.push({fn,delay})},clearInterval(){},
    setTimeout(fn,delay){timers.set(fn,delay);return fn},clearTimeout(id){timers.delete(id)},
    MutationObserver:class {
      constructor(fn){this.fn=fn}
      observe(root){this.root=root;observers.set(root,this.fn)}
      disconnect(){observers.delete(this.root)}
    },
  })
  for (const file of ['media-source','frame-provider','content']) {
    vm.runInContext(readFileSync(new URL('../extension/'+file+'.js',import.meta.url),'utf8'),context)
  }
  const send = payload=>onMessage(payload,{},async()=>{})
  send({command:'start_capture',liveChat:true})
  const tick = intervals.find(i=>i.delay===1000).fn
  const flush=delay=>{for(const [fn,ms] of timers)if(delay===ms){timers.delete(fn);fn()}}
  return {chrome,document,observers,flush,video,playerVideos,setLive:value=>{live=value},tick,send,packets,drawCount:()=>draws,images:()=>packets.filter(p=>p.type==='video_frame')}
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

test('the shipped chat listener reads only fresh live additions without authors or replays',()=>{
  const p=player()
  const doc={URL:'https://www.youtube.com/live_chat?continuation=fixture',readyState:'complete',body:{querySelector:()=>null}}
  const query=p.document.querySelector
  p.document.querySelector=selector=>selector==='iframe#chatframe'?{contentDocument:doc}:query(selector)
  p.tick()
  assert.equal(p.observers.has(doc.body),false)
  p.setLive(true)
  p.tick()
  assert.equal(p.packets.findLast(x=>x.type==='media_state').chatState,'unsupported')
  doc.body.querySelector=()=>({})
  p.tick()
  assert.equal(p.packets.findLast(x=>x.type==='media_state').chatReady,true)
  const callback=p.observers.get(doc.body)
  const node=id=>({id,nodeType:1,closest(){return this},querySelector(k){
    assert.equal(k,'#message');return {textContent:'reaction '+id}
  }})
  callback([{addedNodes:[node(1),node(1),node(2)]}])
  p.flush(500)
  const lines=()=>p.packets.filter(x=>x.type==='live_chat')
  assert.equal(lines().length,1)
  assert.deepEqual(Array.from(lines()[0].lines,x=>x.text),['reaction 1','reaction 2'])
  assert.equal('author' in lines()[0].lines[0],false)
  assert.equal(p.packets.some(x=>x.kind==='chat'),false)
  callback([{addedNodes:Array.from({length:29},(_,i)=>node(i+3))}])
  p.flush(500)
  assert.equal(lines()[1].lines.length,24)
  assert.equal(lines()[1].dropped,5)
  callback([{addedNodes:[node(35)]}])
  p.video.paused=true
  p.tick()
  p.flush(500)
  assert.equal(lines().length,2)
  assert.equal(p.observers.has(doc.body),false)
  p.video.paused=false
  doc.URL='https://www.youtube.com/live_chat_replay?v=demo'
  p.tick()
  assert.equal(p.observers.has(doc.body),false)
  doc.URL='https://www.youtube.com/live_chat?v=other'
  p.tick()
  assert.equal(p.observers.has(doc.body),false)
  doc.URL='https://www.youtube.com/live_chat?v=demo'
  p.video.seekable={length:1,end:()=>90}
  p.tick()
  assert.equal(p.observers.has(doc.body),false)
  p.video.seekable=null
  p.tick()
  assert.ok(p.observers.has(doc.body))
  p.send({command:'stop_capture'})
  assert.equal(p.observers.has(doc.body),false)
})

test('a live edge badge disambiguates an inflated seekable range while the replay guard stays active',()=>{
  const p=player()
  const doc={URL:'https://www.youtube.com/live_chat?continuation=fixture',body:{querySelector:()=>({})}}
  const query=p.document.querySelector
  p.document.querySelector=selector=>selector==='iframe#chatframe'?{contentDocument:doc}:query(selector)
  const badge={disabled:true,getClientRects:()=>[{}]}
  p.video.closest=sel=>sel==='.html5-video-player'?{querySelector:()=>badge}:null
  p.video.seekable={length:1,end:()=>p.video.currentTime+3600}
  p.tick()
  assert.equal(p.packets.findLast(x=>x.type==='media_state').chatState,'ready')
  badge.disabled=false
  p.tick()
  assert.equal(p.packets.findLast(x=>x.type==='media_state').chatState,'delayed')
  assert.equal(p.observers.has(doc.body),false)
})

test('reopening the same chat ignores old callbacks and handles a late first text',()=>{
  const p=player()
  const message={textContent:''}
  const node={id:'pending',nodeType:1,closest(){return this},querySelector(){return message}}
  const body={querySelector:()=>({}),querySelectorAll:()=>[node]}
  const doc={URL:'https://www.youtube.com/live_chat?v=demo',body}
  const query=p.document.querySelector
  p.document.querySelector=key=>key==='iframe#chatframe'?{contentDocument:doc}:query(key)
  p.setLive(true)
  p.tick()
  const old=p.observers.get(body)
  message.textContent='new reaction'
  old([{addedNodes:[node]}])
  p.flush(500)
  assert.equal(p.packets.filter(e=>e.type==='live_chat').length,1)
  p.video.paused=true
  p.tick()
  p.video.paused=false
  p.tick()
  old([{addedNodes:[{...node,id:'stale'}]}])
  p.flush(500)
  assert.equal(p.packets.filter(e=>e.type==='live_chat').length,1)
  assert.equal(p.packets.findLast(e=>e.type==='media_state').chatStats.detected,1)
})

test('a media error suspends frame delivery and recovers with a healthy player',async()=>{
  const p=player()
  p.setLive(true)
  p.video.error={code:3}
  p.tick()
  const media=()=>p.packets.findLast(x=>x.type==='media_state')
  assert.equal(media().playerReady,false)
  assert.equal(media().playerError,'media')
  assert.equal(p.drawCount(),0)
  p.video.error=null
  p.video.currentTime++
  p.tick()
  await new Promise(setImmediate)
  assert.equal(media().playerError,'')
  assert.ok(media().playerReady)
  assert.equal(p.images().length,1)
})

test('renegotiation ignores stale stop messages and invalidated extension contexts release capture',async()=>{
  const p=player()
  p.send({command:'start_capture',shareId:'new'})
  p.send({command:'stop_capture',shareId:'old'})
  p.setLive(true)
  p.tick()
  await new Promise(setImmediate)
  const first=p.drawCount()
  assert.ok(first>0)
  p.chrome.runtime.sendMessage=()=>{throw Error('Extension context invalidated')}
  p.tick()
  assert.equal(p.observers.size,0)
  p.tick()
  assert.equal(p.drawCount(),first)
})
