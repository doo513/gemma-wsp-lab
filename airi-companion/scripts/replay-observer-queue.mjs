// Offline capacity model. Consumes event clocks + measured batch medians,
// never pixels, audio, transcripts or a model server. Outputs estimates only.
import {readFileSync} from 'node:fs'
import {CompanionSession} from '../web/companion-session.mjs'

export function estimate({live,cost,old,frames,cues,first},stress=false){
  const session=new CompanionSession()
  const source={videoId:'offline',isLive:live,batchedLive:live,adaptiveVod:!live,playbackStatus:'playing',
    frameEpoch:1,connectionSeq:1,playbackGen:1,shareId:'offline'}
  session.syncMedia({...source,positionMs:0},first)
  const input=[...frames,...cues].sort((a,b)=>a.t-b.t)
  let i=0,pending=null,due=first,total=0,images=0,saved=0,cuts=0,sampled=0,positionMs=0,busy=false
  let calls={speech:0,page:0,visual:0}
  const waits=[],batches={}
  const end=input.at(-1).t+15000
  for(let t=first;t<=end;t+=100){
    let wake=false
    while(i<input.length && input[i].t<=t){
      const row=input[i++]
      wake=true
      positionMs=Math.max(positionMs,row.pos)
      session.syncMedia({...source,positionMs},t)
      if(row.frameId!=null){
        const sceneCut=stress && row.frameId%9===0
        busy=row.busy
        cuts+=Number(sceneCut)
        session.ingestScene({...source,live,sceneCut,frameId:row.frameId,capturedAt:row.t,mediaPosMs:row.pos},t)
      }else session.ingestCaptionLine({text:'item '+i,wallMs:row.t,mediaPosMs:row.pos,kind:live?'asr':'caption'})
    }
    if(pending && due<=t){
      session.commitObservation(pending.sample,pending.result)
      pending=null
    }
    if(pending || (!wake && (t-first)%1400!==0))continue
    const sample=session.takeObservation(t,busy,t-first)
    if(!sample)continue
    calls[sample.lane]++
    const n=sample.batch.length
    if(n)batches[n]=(batches[n]||0)+1
    images+=n
    sampled+=sample.batch.filter(x=>x.sceneCut).length
    // A sensitivity run, not measured model performance.
    const [tokens,ms]=sample.lane==='speech'?(live?[120,800]:[102,250]):cost[n]||[1400,2663]
    total+=tokens
    saved+=sample.cueKeys.length
    due=t+ms
    for(const time of sample.platform.cueTimes.slice(sample.platform.freshFrom)){
      if(sample.lane==='speech')waits.push(due-time)
    }
    pending={sample,result:{entries:[],inputTokens:tokens,elapsedMs:ms,frameIds:sample.scope.sceneIds||[],
      speechExpected:sample.lane==='speech',speechRecorded:sample.lane==='speech'}}
  }
  waits.sort((a,b)=>a-b)
  return {live,stress,frames:frames.length,selected:images,cues:cues.length,scheduled:saved,
    p95SpeechMs:waits[Math.ceil(waits.length*0.95)-1]??null,cuts,sampled,batches,calls,
    previousTokens:old,estimatedTokens:total,changePercent:+((total/old-1)*100).toFixed(1)}
}

if(process.argv[2]){
  for(const data of JSON.parse(readFileSync(process.argv[2],'utf8'))){
    for(const stress of [false,true])console.log(JSON.stringify(estimate(data,stress)))
  }
}
