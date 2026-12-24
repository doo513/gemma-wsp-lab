import {test} from 'node:test'
import assert from 'node:assert/strict'
import {CompanionSession} from '../web/companion-session.mjs'
import {readFileSync} from 'node:fs'
import vm from 'node:vm'

test('a new chat inherits the active playback generation without inheriting the old chat',()=>{
  const s=new CompanionSession()
  const media={videoId:'v',isLive:false,shareId:'demo',positionMs:1000,frameEpoch:3,connectionSeq:5,playbackGen:4,adaptiveVod:true}
  s.syncMedia(media,1000)
  s.commitTurn('private','previous')
  const current={...s.current}
  s.resetAll()
  s.syncMedia(current,1500)
  s.syncMedia(media,1600)
  assert.equal(s.playbackGen,4)
  assert.deepEqual(s.history,[])
  const event={frameId:1,videoId:'v',mediaPosMs:1400,capturedAt:1600,playbackGen:4,frameEpoch:3,connectionSeq:5}
  assert.equal(s.ingestScene({...event,playbackGen:3},1700),false)
  assert.equal(s.ingestScene(event,1700),true)
})

test('only watched captions are released and growing captions supersede the partial source',()=>{
  const s=new CompanionSession()
  const video={videoId:'v',positionMs:1000,isLive:false,shareId:'demo',playbackGen:1}
  s.syncMedia(video,1000)
  s.ingestVodIndex({videoId:'v',description:'page',chapters:[],segments:[
    {startMs:300,text:'before'},{startMs:1200,text:'initial'},{startMs:5000,text:'skipped'},{startMs:30000,text:'future'}]})
  assert.equal(s.speechArchive.length,0)
  s.syncMedia({...video,positionMs:1600},1600)
  s.ingestCaptionLine({text:'initial revision',kind:'caption',mediaPosMs:1300})
  assert.equal(s.speechArchive.length,1)
  assert.equal(s.ledger.events[0].status,'superseded')
  assert.equal(s.platform().cueIds.at(-1),s.speechArchive[0].id)
  s.syncMedia({...video,positionMs:8500,playbackGen:2},2000)
  assert.deepEqual(s.platform().captions,[])
  assert.equal(s.prepareRuntimeTurn('test').scope.page.description,'page')
})

test('small bright local changes keep screen coordinates and do not label missing objects',()=>{
  const box=vm.createContext({})
  vm.runInContext(readFileSync(new URL('../extension/frame-provider.js',import.meta.url),'utf8'),box)
  const pixels=new Uint8Array(96*54*4)
  const light=(x,on)=>{for(let y=28;y<31;y++)for(let dx=0;dx<3;dx++)pixels.fill(on?240:0,(y*96+x+dx)*4,(y*96+x+dx+1)*4)}
  assert.equal(box.AiriFrames.points(pixels).length,0)
  light(60,true)
  assert.ok(box.AiriFrames.points(pixels)[0][0]>50)
  light(36,true)
  assert.equal(box.AiriFrames.points(pixels).length,2)
  light(60,false)
  assert.ok(box.AiriFrames.points(pixels)[0][0]<50)
})
