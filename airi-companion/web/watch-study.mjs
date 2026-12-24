// Optional long session with the real extension. There is no simulated clock or ingestion API.
// Count only consecutive valid player heartbeats from one selected tab at a time.
const MINUTE = 60_000
const questions = [
  [1, '지금까지 함께 본 내용에서 확인한 핵심 사실과 아직 확인하지 못한 부분을 구분해 줘.'],
  [6, '지금까지 관찰한 내용에서 첫 주제와 가장 최근 주제를 시간순으로 비교해 줘.'],
  [12, '이 영상의 초반부에 어떤 내용이 있었는지 저장된 기록을 직접 조회해 근거 시각과 함께 설명해 줘.'],
  [18, '최근에 관찰한 내용이 도입부와 어떻게 연결돼? 근거가 없으면 구분해 줘.'],
  [23, '현재 화면을 원본 한 장으로 직접 확인해서 보이는 글자와 장면을 설명해 줘.'],
  [27, '지금까지의 기록을 조회해서 중간에 바뀐 핵심 사실 두 가지를 시각과 함께 알려 줘.'],
  [31, '저장된 관찰 기록을 조회하고, 시작·중반·현재의 흐름과 앞서 확인한 화면을 시간순으로 요약해 줘. 확인 불가한 구간은 명시해 줘.'],
]

export class WatchStudy {
  constructor() {
    this.runs = new Map()
    this.last = null
    this.asked = false
  }

  detach() { this.last = null }

  tick(packet, time, status) {
    if (!status?.connected || status.client !== 'airi-chrome-mv3' ||
        !packet.videoId || packet.site !== 'youtube' || packet.playbackStatus !== 'playing' ||
        packet.isAd || !packet.watchable || packet.seeked || !Number.isFinite(packet.playerMs)) {
      this.detach()
      return null
    }
    const mode=packet.isLive?'live':'vod'
    const key=mode+'-'+packet.videoId+(packet.runId?'@'+packet.runId:'')
    const run=this.runs.get(key) || {key,mode,elapsed:0,next:0,logged:-1,startedAt:packet.playerMs}
    this.runs.set(key,run)
    if (key===this.last?.key) {
      const wall=time-this.last.time
      const advanced=packet.playerMs-this.last.position
      if (wall>0 && wall<=8500 && advanced>0 && advanced<=wall*2.5+500) run.elapsed+=Math.min(wall,advanced)
    }
    this.last={key,time,position:packet.playerMs}
    return run
  }

  async update(packet, state, ask, report, time=performance.now()) {
    const run=this.tick(packet,time,state.extBridge)
    if (!run || run.done) return
    const elapsedMs=Math.floor(run.elapsed)
    if (Math.floor(run.elapsed/30000)>run.logged) {
      run.logged=Math.floor(run.elapsed/30000)
      report({key:run.key,stage:'watch',elapsedMs,positionMs:packet.playerMs,
        frames:state.extBridge.framesReceived,captions:state.extBridge.captionsReceived})
    }
    const next=questions[run.next]
    if (!next || this.asked || state.busy || state.switching || !state.connected || run.elapsed<next[0]*MINUTE) return
    this.asked=true
    try {
      const response=await ask(next[1])
      if (this.last?.key!==run.key) return
      report({key:run.key,stage:'question',minute:next[0],elapsedMs,positionMs:packet.playerMs,
        question:next[1],tools:response?.toolsUsed||[],failed:!response,firstMs:response?.firstMs,
        plan:response?.plan,results:response?.toolSteps?.map(x=>({tool:x.tool,ok:!x.error&&x.found!==false})),
        frames:response?.attachedCount,readSeq:response?.readSeq,protocolRetry:response?.protocolRetry})
      run.next++
      if(run.next===questions.length){
        run.done=true
        report({key:run.key,stage:'complete',elapsedMs})
      }
    } finally { this.asked=false }
  }
}
