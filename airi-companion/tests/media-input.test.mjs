import test from 'node:test'
import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'
import vm from 'node:vm'

function load(overrides={}) {
  const context=vm.createContext({crypto,performance,TextEncoder,Blob,DOMException,...overrides})
  for (const name of ['media-source','frame-provider']) {
    vm.runInContext(readFileSync(new URL('../extension/'+name+'.js',import.meta.url),'utf8'),context)
  }
  return {tracker:new context.AiriMedia.MediaSourceTracker(),...context.AiriFrames}
}

function player(src) {
  const ownerDocument={defaultView:{getComputedStyle:()=>({}),innerWidth:1000,innerHeight:800}}
  return {isConnected:true,localName:'video',ownerDocument,
    getBoundingClientRect:()=>({width:600,height:450,left:0,top:0,right:600,bottom:450}),
    paused:false,readyState:4,videoWidth:640,videoHeight:480,currentSrc:src,currentTime:20,duration:100}
}

test('standard players survive node replacement, separate different media and omit signed URLs',()=>{
  const {tracker}=load()
  const a=player('https://test.invalid/v?signature=abc')
  const id=tracker.identify(a,'')
  assert.match(id,/^web-[a-f0-9-]+$/)
  a.isConnected=false
  const replacement=player(a.currentSrc)
  assert.equal(tracker.identify(replacement,''),id)
  replacement.currentSrc='blob:local-next'
  assert.notEqual(tracker.identify(replacement,''),id)
})

test('sticky primary yields to user interaction and picture in picture',()=>{
  const {tracker}=load()
  const a=player('main'), b=player('preview')
  const doc={querySelectorAll:s=>s==='video'?[a,b]:[]}
  assert.equal(tracker.find(doc,0),a)
  tracker.identify(a,'')
  tracker.choose(b)
  assert.equal(tracker.find(doc,1),b)
  a.ownerDocument.pictureInPictureElement=a
  assert.equal(tracker.find(doc,2),a)
})

test('a finite DVR with a moving window and a stream qualify, an unknown length alone does not',()=>{
  const {tracker}=load()
  const v=player('blob:local')
  v.duration=Infinity
  assert.equal(tracker.live(v,'auto',false,0),false)
  let start=10
  v.duration=250
  v.seekable={length:1,start:()=>start,end:()=>start+200}
  assert.equal(tracker.live(v,'auto',false,0),false)
  start+=4
  assert.equal(tracker.live(v,'auto',false,4000),true)
  assert.equal(tracker.live(v,'vod',true,4001),false)
  v.duration=Infinity
  v.srcObject={getVideoTracks:()=>[{readyState:'live'}]}
  assert.equal(tracker.live(v,'auto',false,4010),true)
})

test('active text excludes future cues, non-caption tracks and disabled tracks',()=>{
  const {tracker}=load()
  const v=player('video')
  const cue=(text,startTime=19)=>({startTime,endTime:40,text})
  v.textTracks=[{kind:'metadata',activeCues:[cue('ignore')]},
    {kind:'subtitles',mode:'disabled',activeCues:[cue('disabled')]},
    {kind:'captions',mode:'showing',activeCues:[cue('hello'),cue('future',24)]},
    {kind:'chapters',activeCues:[cue('step 1')]}]
  const s=tracker.activeText(v)
  assert.equal(s.text,'hello')
  assert.equal(s.start,19000)
  assert.equal(s.chapter,'step 1')
})

test('decoder timing cannot reset the VOD clock and frames close even on draw failure',async()=>{
  let closed=0, fail=false
  class VideoFrame {timestamp=0;close(){closed++}}
  const document={createElement:()=>({getContext:()=>({drawImage(){if(fail)throw Error('draw')}}),
    toDataURL:()=> 'data:image/jpeg;base64,abc'})}
  const {FrameProvider}=load({VideoFrame,document})
  const v=player('example')
  const reader=new FrameProvider()
  const frame=await reader.read(v,{metadata:{mediaTime:19.951}})
  assert.equal(frame.mediaPosMs,19951)
  assert.equal(frame.presentedMs,19951)
  assert.equal(frame.frameUs,0)
  assert.equal(frame.playerMs,20000)
  assert.equal((await reader.read(v)).mediaPosMs,20000)
  fail=true
  await assert.rejects(reader.read(v),/draw/)
  assert.equal(closed,3)
  v.mediaKeys={}
  await assert.rejects(reader.read(v),{name:'NotAllowedError'})
  assert.equal(closed,3)
})

test('binary wire uses UTF-8 byte lengths and never puts JPEG bytes in JSON',async()=>{
  const {envelope}=load()
  const blob=envelope({type:'video_frame',videoId:'테스트',jpeg:new Uint8Array([255,216,255,217]).buffer})
  const data=new Uint8Array(await blob.arrayBuffer())
  assert.equal(new TextDecoder().decode(data.subarray(0,4)),'AIR2')
  const len=new DataView(data.buffer).getUint32(4)
  assert.deepEqual(JSON.parse(new TextDecoder().decode(data.subarray(8,8+len))),{type:'video_frame',videoId:'테스트'})
  assert.deepEqual([...data.subarray(8+len)],[255,216,255,217])
})
