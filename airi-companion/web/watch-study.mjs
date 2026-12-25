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

const fieldQuestions=[
  questions[0],
  [2.5,'현재 화면을 원본 한 장으로 직접 확인해서 보이는 글자와 장면을 설명해 줘.'],
  [4.5,'직전 1분간 들린 발화나 표시 자막을 검색해 시각과 요지를 알려 줘. 없으면 화면 묘사와 구분해 줘.'],
  questions[1],
  [7.5,'이번 시청의 02:28~02:38 원본 화면과 저장 기록을 재확인해 어떤 변화가 있었는지 알려 줘. 근거가 없는 부분은 밝혀 줘.'],
  [9.5,'이번 대화에서 내가 맨 처음 물어본 질문과 네 답을 대화 기록에서 찾아 한 문장으로 요약해 줘.'],
  [10.5,'시작 부분과 중반의 주요 사건을 관찰 기록으로 확인하고 당시의 자막이나 전사와 비교해 줘. 근거 시각과 빠진 부분도 알려 줘.'],
  questions[2],
]
// Extra probes are confined to explicit field studies. They do not set
// an action, a source, or an expected output on the agent request.
const fieldLive=[...fieldQuestions,
  [0.25,'지금 시청자들이 라이브 채팅에 남긴 반응은 어때? 받은 메시지가 없으면 그렇게 알려 줘.'],
  [8.5,'최근 실시간 댓글에서 시청자들이 어떤 이야기를 하고 있어?']
].sort((a,b)=>a[0]-b[0])
export function toolOutcome(step) {
  if (step.executed===false) return 'rejected'
  if (step.error) return 'failed'
  if (step.found===false) return 'empty'
  return 'returned'
}

export function describeTools(response) {
  const steps=response?.toolSteps || []
  if (!steps.length) return response?.toolsUsed?.length ? '도구 '+response.toolsUsed.join(', ') : '도구 미사용'
  const labels={rejected:'실행 거절',failed:'실행 오류',empty:'결과 없음',returned:'결과 수신'}
  return steps.map(step=>step.tool+' · '+labels[toolOutcome(step)]).join(', ')
}

export class WatchStudy {
  constructor(field=false) {
    this.questions=field?fieldQuestions:questions
    this.runs = new Map()
    this.last = null
    this.asked = false
  }

  detach() { this.last = null }

  tick(packet, time, status) {
    if (!status?.connected || status.client !== 'airi-chrome-mv3' ||
        !packet.videoId || !['youtube','web'].includes(packet.site) || packet.playbackStatus !== 'playing' ||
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
        bridgeVersion:state.extBridge.bridgeVersion,frames:state.extBridge.framesReceived,captions:state.extBridge.captionsReceived,
        captionLines:state.extBridge.captionLines,asrLines:state.extBridge.asrLines,
        chatState:state.extBridge.chatState,chatStats:state.extBridge.chatStats,
        chatLines:state.extBridge.chatLines,audioTrack:state.extBridge.audioTrack,audioContext:state.extBridge.audioContext,
        pcmPackets:state.extBridge.pcmPackets,pcmDropped:state.extBridge.pcmDropped,asrFailures:state.extBridge.asrFailures,connectionSeq:state.extBridge.connectionSeq,
        sceneSamples:state.extBridge.sceneSamples,binaryFrames:state.extBridge.binaryFrames,frameBytes:state.extBridge.framePayloadBytes,
        lastFrameInput:state.extBridge.lastFrameInput})
    }
    const schedule=run.mode==='live' && this.questions===fieldQuestions ? fieldLive : this.questions
    const next=schedule[run.next]
    if (!next || this.asked || state.busy || state.switching || !state.connected || run.elapsed<next[0]*MINUTE) return
    this.asked=true
    try {
      const response=await ask(next[1])
      if (this.last?.key!==run.key && !(response?.run && run.key.endsWith('@'+response.run))) return
      report({key:run.key,stage:'question',minute:next[0],elapsedMs,positionMs:packet.playerMs,
        question:next[1],tools:response?.toolsUsed||[],failed:!response,firstMs:response?.firstMs,
        passes:response?.passes,source:response?.source,domFirstMs:response?.domFirstMs,plan:response?.plan,results:response?.toolSteps?.map(x=>({tool:x.tool,ok:!x.error&&x.found!==false&&x.executed!==false,
          executed:x.executed!==false,outcome:toolOutcome(x)})),
        frames:response?.attachedCount,readSeq:response?.readSeq,verification:response?.verification?.status,reviewed:response?.reviewed,protocolRetry:response?.protocolRetry})
      run.next++
      if(run.next===schedule.length){
        run.done=true
        report({key:run.key,stage:'complete',elapsedMs})
      }
    } finally { this.asked=false }
  }
}
