// Isolate the state transition in library.activate -> syncMedia on the
// installed 0.6.0 code. This is separate from the actual Chrome measurements.
import { CompanionSession } from '../../../web/companion-session.mjs'
const session=new CompanionSession()
const media = {videoId:'fixture',title:'A',frameEpoch:7,connectionSeq:1,
  adaptiveVod:true,isLive:false,playbackStatus:'playing',positionMs:1000,playbackGen:2}
session.syncMedia(media,1000)
session.notePlaybackJump(2)
const saved=session.current
const scene={frameId:1,videoId:'fixture',mediaPosMs:1100,capturedAt:1100,
  playbackGen:2,frameEpoch:7,connectionSeq:1}
console.log('before new chat',session.playbackGen,session.ingestScene(scene,1200))
session.resetAll()
session.syncMedia({...saved},1500)
session.syncMedia({...media},1600)
console.log('after new chat',session.playbackGen,'player',scene.playbackGen,
  session.ingestScene({...scene,capturedAt:1700,frameId:2},1800))
