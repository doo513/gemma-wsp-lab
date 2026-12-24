// Only imported by Vite's isolated benchmark build. Actual WebView, form, bridge and model.
const delay = ms => new Promise(resolve => setTimeout(resolve, ms))
function board(home) {
  const c = document.createElement('canvas')
  c.width = 960
  c.height = 540
  const ctx = c.getContext('2d')
  ctx.fillStyle = home === 1 ? '#16223f' : '#174838'
  ctx.fillRect(0,0,960,540)
  ctx.textAlign = 'center'
  ctx.fillStyle = '#f6f8fe'
  ctx.font = 'bold 46px Arial'
  ctx.fillText('LIVE FOOTBALL     •     SCORE',480,100)
  ctx.fillStyle = '#ffd750'
  ctx.font = 'bold 146px Arial'
  ctx.fillText(home+' - 0',480,305)
  ctx.font = 'bold 52px Arial'
  ctx.fillStyle = '#ffffff'
  ctx.fillText('SEOUL                         BUSAN',480,410)
  return c.toDataURL('image/jpeg',0.93)
}
export async function exercise({ invoke, state, episode, flush }) {
  const cmd = (op,data={}) => invoke('benchmark_step',{op,data})
  const log = (kind,fields={}) => cmd('log',{kind,at:Date.now(),...fields})
  const waitFor = async (check,name,ms=45000) => {
    const start=Date.now()
    while (!check()) {
      if (Date.now()-start>ms) throw Error(name+' '+(state.connectionError || '')+' '+JSON.stringify([episode.lastSample, state.feedItems.slice(-3)]))
      await delay(100)
    }
  }
  const send = p => cmd('send',p)
  const media = positionMs => send({type:'media_state',site:'youtube',url:'https://www.youtube.com/watch?v=benchYT001A',
    title:'테스트 경기',channel:'AIRI',positionMs,durationMs:360000,paused:false,isLive:true})
  const frame = async (home, t) => {
    await media(t)
    await send({type:'video_frame',width:960,height:540,wallMs:Date.now(),mediaPosMs:t,sceneCut:true,jpegBase64:board(home)})
  }
  async function ask(key, text, meanwhile=null) {
    const start=Date.now()
    const draft=document.querySelector('#draft')
    draft.value=text
    draft.dispatchEvent(new Event('input',{bubbles:true}))
    document.querySelector('#chat-form').requestSubmit()
    await waitFor(()=>state.busy,'chat admission',5000)
    if (meanwhile) await meanwhile()
    await waitFor(()=>!state.busy,'chat completion',60000)
    const fin=state.lastFinishedMeta
    await flush()
    await log('answer',{key,text,started:start,elapsedMs:Date.now()-start,reply:state.messages.at(-1)?.content,
      readSeq:fin?.readSeq,tools:fin?.toolsUsed,steps:fin?.toolSteps,verification:fin?.verification,frames:fin?.attachedCount,cache:fin?.promptCachedTokens,
      error:fin?null:document.querySelector('#messages')?.innerText?.slice(-180)})
  }
  const observed = async (key,n) => {
    await waitFor(()=>episode.beatLog.length>=n,'observation '+key)
    await flush()
    await log('observed',{key,beat:episode.beatLog.at(-1),card:episode.ledger.exportStateCardSnapshot(),busy:state.busy})
  }
  try {
    const {phase} = await cmd('ready')
    await log('startup',{phase,restored:episode.ledger.sessionStatus,events:episode.ledger.events.length,
      tasks:episode.ledger.tasks.length,card:episode.ledger.exportStateCardSnapshot(),memory:await invoke('memory_status')})
    await waitFor(()=>state.connected,'model',160000)
    if (phase==='temporal' || phase==='temporal-shapes') {
      // The real unpacked MV3 extension drives the bridge. Do not inject a
      // sample, a caption, or ground truth into the observation prompt.
      await log('player_ready',{phase})
      await waitFor(()=>state.extBridge?.connected && episode.current?.videoId,'extension',80000)
      await waitFor(()=>episode.current?.playbackStatus==='paused' &&
        episode.current.positionMs>=39000,'playback',110000)
      await waitFor(()=>!state.beatBusy,'observer drain',45000)
      await flush()
      const st=await invoke('ws_ingest_status')
      await log('timeline',{frames:st.framesReceived,binary:st.binaryFrames,bytes:st.framePayloadBytes,
        captions:st.captionLines,positionMs:st.positionMs,beats:episode.beatLog,run:episode.current.episodeId})
      await ask('sequence',phase==='temporal-shapes'
        ? '저장된 관찰 기록을 직접 조회해서 도형의 색과 위치가 시간 순서대로 어떻게 변했는지 시각과 함께 알려 줘. 확인하지 못한 부분은 구분해 줘.'
        : '저장된 관찰 기록을 직접 조회해서 양쪽 점수가 어떤 순서로 바뀌었는지, 중간에 잠깐 나타난 문구가 있었는지 시각과 함께 알려 줘. 기록이 없으면 확인할 수 없다고 해 줘.')
      await log('complete',{phase,memory:await invoke('memory_status')})
      return
    }
    await cmd('connect')
    await waitFor(()=>state.extBridge?.connected,'bridge',8000)
    if (phase==='evidence'){
      await media(1000)
      await waitFor(()=>episode.current?.isLive,'live source')
      await delay(2500)
      await media(3600)
      await waitFor(()=>state.extBridge?.ready,'ready handshake')
      const c=document.createElement('canvas')
      c.width=820;c.height=460
      const g=c.getContext('2d')
      for(const [n,pattern] of [[1,[0,0]],[2,[0,1]],[3,[1,0]],[4,[1,1]]]){
        g.fillStyle='#292831';g.fillRect(0,0,820,460)
        for(let i=0;i<2;i++) {
          const x=235+i*350
          g.fillStyle='#080a0b';g.fillRect(x-46,249,92,72)
          g.beginPath();g.arc(x,196,71,0,Math.PI*2)
          g.fillStyle=pattern[i]?'#fff4a0':'#393c3e';g.fill()
          g.strokeStyle='#bbbec2';g.lineWidth=4;g.stroke()
        }
        await media(n*5000)
        await send({type:'video_frame',width:820,height:460,mediaPosMs:n*5000,wallMs:Date.now(),sceneCut:true,jpegBase64:c.toDataURL('image/jpeg',.91)})
        await observed('sample'+n,n)
      }
      await send({type:'caption_or_chat',kind:'caption',text:'등록 인원 중 3분의 2는 수업을 처음 듣습니다.',wallMs:Date.now()})
      await delay(200)
      await ask('now','현재 원본 화면에서 보이는 두 물체의 왼쪽과 오른쪽 상태를 확인해 줘.')
      await ask('sequence','저장된 영상 기록을 조회해 장면 상태가 바뀐 순서를 근거 시각과 함께 말해 줘.')
      await ask('ratio','조금 전 수강생 비율이 얼마였어?')
      await ask('compound','저장된 시각별 장면의 변화와 자막에 나온 수강생의 비율을 각각 조회해서 알려 줘.')
      await ask('conversation','이번 대화의 첫 번째 질문과 답변을 대화 기록에서 직접 검색해 줘.')
      await ask('no','화면을 보거나 조회하지 말고 인사만 해 줘.')
      await log('complete',{phase})
      return
    }
    if (phase === 'youtube' || phase === 'youtube_restore') {
      await log('player_ready',{phase})
      let lastPos=0, seen=0, stop=false, previous=null, live=false, delivered=0, lastCaption=''
      const requested=new Set()
      const canvas=document.createElement('canvas')
      canvas.width=24
      canvas.height=14
      const ctx=canvas.getContext('2d',{willReadFrequently:true})
      const feed = async () => {
        while (!stop) {
          const ctrl = await cmd('control')
          if (ctrl?.type === 'request_frame') {
            requested.add(ctrl.requestId)
            await log('demand',{requestId:ctrl.requestId,videoId:ctrl.videoId})
          }
          const sample=await cmd('sample',seen+1)
          if(!sample){ await delay(120); continue }
          seen++
          const {positionMs,durationMs,url,width,height,jpegBase64}=sample
          if(!url?.startsWith('https://www.youtube.com/watch?v=') || !Number.isFinite(positionMs)) throw Error('player sample')
          const videoId=new URL(url).searchParams.get('v')
          live=sample.isLive===true
          await send({type:'media_state',site:'youtube',url,title:sample.title,channel:sample.channel||'',
            positionMs,durationMs,paused:false,isLive:live,seeked:false})
          if (sample.caption && sample.caption!==lastCaption) {
            lastCaption=sample.caption
            await send({type:'caption_or_chat',kind:'caption',text:lastCaption,mediaPosMs:positionMs,wallMs:Date.now()})
          }
          if (!live && (seen===1 || sample.chapter)) {
            await send({type:'vod_index',videoId,url,title:sample.title,channel:sample.channel||'',
              chapters:sample.chapter?[{startMs:positionMs,title:sample.chapter}]:[],segments:[],wallMs:Date.now()})
          }
          lastPos=positionMs
          await log('platform',{seen,positionMs,title:sample.title,live,caption:Boolean(sample.caption),
            chapter:sample.chapter||'',image:Boolean(jpegBase64),busy:state.busy})
          if (!jpegBase64) continue
          if (!live && !requested.delete(sample.requestId)) throw Error('unexpected unsolicited VOD image')
          const img=new Image()
          img.src='data:image/jpeg;base64,'+jpegBase64
          await img.decode()
          ctx.drawImage(img,0,0,24,14)
          const rgb=ctx.getImageData(0,0,24,14).data
          const diff=previous ? rgb.reduce((sum,v,i)=>sum+Math.abs(v-previous[i]),0)/(24*14*3) : 255
          previous=rgb
          await send({type:'video_frame',width,height,videoId,requestId:sample.requestId||'',wallMs:Date.now(),mediaPosMs:positionMs,sceneCut:diff>=22,jpegBase64})
          delivered++
          await log('frame',{seen,positionMs,width,height,delivered,requestId:sample.requestId||'',cut:diff>=22,busy:state.busy})
        }
      }
      if (phase === 'youtube_restore') {
        const tail=episode.ledger.events.filter(row=>['media','browser_dom'].includes(row.source)).at(-1)
        const videoId=String(tail?.appOrUrl||'').split('video:')[1]
        if(!videoId)throw Error('no saved player event')
        await send({type:'media_state',site:'youtube',url:'https://www.youtube.com/watch?v='+videoId,
          title:'YouTube',positionMs:tail.mediaPositionMs,durationMs:0,paused:true,isLive:false})
        await waitFor(()=>episode.current?.videoId===videoId,'restored player',8000)
        await ask('remember','직전에 같이 보던 영상에서 무엇을 봤는지 저장된 관찰 기록을 조회해서 시각과 함께 알려줘.')
      } else {
        let failed=''
        const pump=feed().catch(e=>{failed=String(e)})
        try {
          await waitFor(()=>seen>=2 || failed,'waiting for visible YouTube player frames',120000)
          if(failed)throw Error(failed)
          await observed('early',1)
          await log('initial_route',{live,delivered,frames:(await invoke('ws_ingest_status')).framesReceived})
          if(live) {
            await ask('scene','방금 관찰한 뉴스 화면의 주요 내용과 보이는 글자를 설명해 줘.')
            await waitFor(()=>episode.beatLog.length>=2 || failed,'second live observation',45000)
            await ask('detail','원본 화면을 확대해서 현재 방송 자막을 직접 읽어 줘.')
            await waitFor(()=>episode.beatLog.length>=3 || failed,'third live observation',45000)
            await ask('change','첫 관찰과 최신 관찰의 내용을 시간순으로 비교해 줘.')
            await ask('past','영상의 '+Math.floor(episode.beatLog[0].mediaPosMs/1000)+'초 시점의 저장된 프레임을 직접 열어서 보이는 정보를 확인해 줘.')
          } else {
            await ask('platform','이미지는 열지 말고, 지금 보고 있는 영상의 제목과 채널, 재생 시각을 알려 줘.')
            await log('before_request',{delivered,frames:(await invoke('ws_ingest_status')).framesReceived})
            await ask('detail','현재 영상의 원본 화면을 한 장 열어 직접 확인해서 지금 무엇이 보이는지 설명해 줘.')
            await ask('change','지금까지의 관찰 내용과 방금 확인한 화면을 구분해서 요약해 줘. 새 화면은 요청하지 마.')
          }
          if(failed)throw Error(failed)
          await log('timeline',{seen,lastPos,live,delivered,beats:episode.beatLog,framesReceived:(await invoke('ws_ingest_status')).framesReceived})
        } finally {stop=true; await pump}
      }
      await flush()
      await log('complete',{phase,memory:await invoke('memory_status')})
      return
    }
    // Reopen past both recorded positions. Reopening at 00:30 must hide the 00:37 score.
    await media(phase==='restore' ? 39000 : 30000)
    await waitFor(()=>episode.current?.videoId==='benchYT001A','media',8000)
    if(phase==='restore') {
      await ask('restart','이 경기에서 마지막으로 기록한 점수는 몇 대 몇이었어?')
      await ask('recall','저장된 사건 기록에서 서울과 부산의 이전 경기 점수를 조회하고 근거를 알려줘.')
    } else {
      await frame(1,30000)
      await delay(1300)
      await log('input_check',{status:await invoke('ws_ingest_status'),scope:episode.runtimeScope()})
      await observed('A',1)
      await ask('during','내가 질문한 시점의 경기 점수와 두 팀 이름을 먼저 말하고, 그 점수가 의미하는 상황을 세 문장으로 설명해 줘.',async()=>{
        await delay(220)
        await frame(2,37000)
        await log('second_input',{busy:state.busy})
      })
      await observed('B',2)
      await ask('current','그사이 현재 점수가 어떻게 바뀌었어?')
      await ask('zoom','지금 화면을 확대해서 왼쪽 팀의 영문 표기를 원본에서 확인해 줘.')
      await send({type:'caption_or_chat',kind:'caption',text:'오늘의 확인 번호는 파랑새 4827입니다.',mediaPosMs:37000,wallMs:Date.now()})
      await waitFor(()=>episode.speechArchive.length>0,'caption',5000)
      await ask('transcript','영상의 자막 기록에서 파랑새를 직접 검색해서 원문을 그대로 인용해 줘.')
      await ask('memory','기억 저장소에서 경기 기록을 직접 조회한 결과로 이전 점수와 최근 점수를 비교해 줘.')
      await ask('negative','화면을 바꾸거나 검색하지 마. 새로고침이라는 말의 뜻만 짧게 설명해 줘.')
    }
    await flush()
    await log('complete',{phase,memory:await invoke('memory_status')})
  } catch(error) {
    await log('error',{error:String(error),details:String(error.stack||'').slice(0,360)})
  } finally {
    await delay(250)
    await cmd('exit')
  }
}
