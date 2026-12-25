// One observer slot. Admission depends on measured load, signal timing and
// user activity only. All decisions here operate on metadata, never utterances.
export class ObservationPolicy {
  constructor() {
    this.samples=[]
    this.lastVisual=null
    this.lastSpeech=null
    this.lastKind=null
  }

  record(sample,result) {
    const tokens=result.inputTokens
    if(!Number.isSafeInteger(tokens)||tokens<0)return
    this.samples.push({at:sample.dispatched,tokens,n:result.frameIds?.length||0})
    if(this.samples.length>128)this.samples.shift()
  }

  budget(t,live) {
    while(this.samples.length && t-this.samples[0].at>=60000)this.samples.shift()
    const limit=live?15000:7000
    const elapsed=Math.max(10000,Math.min(60000,t-(this.samples[0]?.at??t)+1000))
    const used=this.samples.reduce((n,x)=>n+x.tokens,0)
    const load=used/(limit*elapsed/60000)
    return {used,load,limit}
  }

  // Never starve speech behind a busy live feed. Give a change and its
  // predecessor priority until the speech deadline, then alternate.
  choose({speech,visual,oldestMs,ageMs,cut,full,busy,now,final,load=0}) {
    if(!speech)return visual?'visual':null
    const since=now-(this.lastSpeech?.dispatched??-Infinity)
    const overdue=oldestMs>=6200 || speech>=5
    const interval=busy?5400:3800+Math.round(1400*Math.min(1,Math.max(0,(load-0.85)*4)))
    const ready=overdue || (since>=interval &&
      (final || speech>=2 || oldestMs>=2400 || (!visual && !busy && since>=5600)))
    if(visual && ageMs>=6400)return 'visual'
    if(ready && (!visual || (overdue && this.lastKind!=='speech') ||
        (!cut && !full && this.lastKind!=='speech')))return 'speech'
    return visual?'visual':null
  }

  // In overload drop only intermediate sampling opportunities. Protect
  // transient changes, their immediate context and the last state.
  select(batch,load,busy) {
    if(batch.length<2 || load<0.85)return batch
    const count=Math.max(1,Math.min(batch.length,Math.floor(batch.length/Math.max(1,load+(busy?0.3:0)))))
    const chosen=new Set([batch.length-1])
    const cut=batch.findIndex(x=>x.sceneCut||x.selection==='cut')
    if(cut>=0){
      chosen.add(cut)
      if(cut>0)chosen.add(cut-1)
    }
    if(count>1)chosen.add(0)
    while(chosen.size<count){
      let best=-1,index=-1
      for(let i=0;i<batch.length;i++){
        if(chosen.has(i))continue
        const dist=Math.min(...Array.from(chosen,j=>Math.abs(batch[i].capturedAt-batch[j].capturedAt)))
        const score=dist+(batch[i].regionHint?1000:0)+(batch[i].sceneCut?4000:0)
        if(score>best){best=score;index=i}
      }
      chosen.add(index)
    }
    return batch.filter((_,i)=>chosen.has(i))
  }
}
