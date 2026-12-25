'use strict'

const $ = id => document.getElementById(id)

let pending=false, polling=false, actionError=''
const chatLabels={
  loading:'불러오는 중', absent:'창 없음', inaccessible:'접근 제한', delayed:'라이브 시점에서 멀어짐',
  replay:'다시보기', stale:'영상 전환 중', paused:'일시정지', unsupported:'메시지 목록 없음',
  policy:'앱 수집 허용 대기', off:'수집 중지'
}

function renderPopupState(st) {
  const ws=st?.wsStatus||{}
  const m=st?.mediaState
  const active=st?.activeTabId!=null
  const connected=active && ws.connected
  const badge=$('status-badge')
  const show=(kind,label,notes)=>{
    badge.className='badge '+kind
    badge.textContent=label
    $('info-box').textContent=notes.filter(Boolean).join('\n')
  }
  $('disconnect-btn').hidden=!active
  $('connect-btn').textContent=pending?'처리 중…':connected?'현재 탭으로 다시 연결':active?'다시 연결':'현재 탭 함께 보기'
  $('connect-btn').disabled=$('disconnect-btn').disabled=pending
  if(actionError || !st || st.ok===false)return show('err','확인 필요',[actionError||'확장 서비스에 연결할 수 없습니다. 확장을 새로고침해 주세요.'])
  if(active && ['connecting','retrying'].includes(ws.phase)){
    return show('ad',ws.phase==='retrying'?'재연결 중':'연결 중',[ws.error||'AIRI의 연결 응답을 기다리고 있습니다.'])
  }
  if(ws.error)return show('err','연결 오류',[ws.error])
  if(!connected)return show('off','대기',[
    '일반 영상은 첫 장면과 변화를 확인합니다. 라이브 채팅은 작성자 정보 없이 최대 3분, 256건, 48 KiB까지 임시 보관합니다.'
  ])
  if(m?.playerError)return show('err','재생 오류',[
    'AIRI 연결은 정상입니다. 영상 플레이어에서 오류가 발생했습니다. 이 탭의 재생을 확인해 주세요.',
    '재생이 복구되면 자동으로 수집을 재개합니다.'
  ])
  if(m?.protectedVideo)return show('off','보호 영상',['보호된 영상은 수집하지 않습니다.'])
  if(!m?.playerReady)return show('off','영상 대기',['AIRI에 연결했습니다. 탭에서 재생할 영상을 선택해 주세요.'])
  if(m.isAd)return show('ad','광고 중',['광고가 끝나면 자동으로 다시 관찰합니다.'])
  if(ws.mediaAt && Date.now()-ws.mediaAt>10000)return show('ad','입력 지연',[
    'AIRI에 연결됐지만 탭의 재생 정보가 10초 이상 갱신되지 않았습니다. 탭을 확인해 주세요.'
  ])
  const counts=ws.sent||{}
  const audio=ws.hasAudio ? (ws.audioContext==='suspended'?'오디오 일시정지':
    ws.audioCaptureEnabled?'음성 전사 요청 중':'탭 오디오 준비됨'):'탭 오디오 없음'
  const chat=m.isLive && m.site==='youtube' ? '채팅 · '+(m.chatState==='ready'?
    '감지 '+(m.chatStats?.detected||0)+'건 / 전송 '+(m.chatStats?.forwarded||0)+'건':
    chatLabels[m.chatState]||'확인 중') : ''
  const mode=m.isLive?'라이브':m.adaptiveVod?'일반 · 장면':'일반 · 요청'
  const frame=m.captureIssue==='restricted'?'영상 픽셀 접근이 제한됐습니다.':
    m.captureIssue?'프레임 읽기 실패 · 다음 화면에서 재시도합니다.':''
  const noCaptions=m.site==='youtube' && !m.isLive && m.indexState==='no_track' && !m.lastCueAt
  show(m.paused?'off':'live',m.paused?'일시정지':mode,[
    (m.title||'').slice(0,72),
    '이번 연결 전송 · 화면 '+(counts.frames||0)+'장 / 자막 '+(counts.captions||0)+'건',
    m.isLive?audio+' · 음성 '+(counts.audio||0)+'묶음':'',chat,
    noCaptions?(m.captionsOn?'자막은 켜져 있지만 아직 본문이 없습니다.':'발화 기록이 필요하면 영상 자막을 켜 주세요.'):'',
    counts.backpressure?'전송 지연으로 '+counts.backpressure+'건 제외':'',
    frame,ws.captureWarning,st.warning
  ])
}

let latest=null
async function refresh(initial=false) {
  if(polling || pending)return
  polling=true
  try {
    const st=await chrome.runtime.sendMessage({target:'background',command:'get_popup_state'})
    if(pending)return
    latest=st
    if(initial){
      if(st?.mode)$('mode').value=st.mode
      if(typeof st?.adaptive==='boolean')$('adaptive-vod').checked=st.adaptive
    }
    renderPopupState(st)
  } catch {
    if(!pending)renderPopupState(null)
  } finally {polling=false}
}

async function command(connect){
  if(pending)return
  actionError=''
  const token=$('token-input').value.trim()
  if(connect && !token){
    actionError='AIRI 설정에서 브리지 토큰을 복사해 붙여넣어 주세요.'
    renderPopupState(latest)
    $('token-input').focus()
    return
  }
  pending=true
  renderPopupState(latest)
  try {
    let msg={target:'background',command:'disconnect'}
    if(connect){
      const [tab]=await chrome.tabs.query({active:true,currentWindow:true})
      if(!tab?.id || !/^https?:\/\//i.test(tab.url||'')){
        actionError='영상을 재생할 웹 탭에서 열어 주세요.'
        return
      }
      const audioAllowed=$('audio-perm').checked
      await chrome.storage.local.set({bridgeToken:token,allowTabCapture:audioAllowed})
      msg={target:'background',command:'connect_current_tab',tabId:tab.id,token,
        mode:$('mode').value,vodPolicy:$('adaptive-vod').checked?'adaptive':'demand',
        cropAllowed:$('crop-perm').checked,audioAllowed}
    }
    const res=await chrome.runtime.sendMessage(msg)
    if(!res?.ok)actionError=res?.error||'확장 요청에 실패했습니다. 탭을 다시 확인해 주세요.'
  } catch {
    actionError='브리지 요청을 마치지 못했습니다. 확장 및 탭 상태를 확인해 주세요.'
  } finally {
    pending=false
    renderPopupState(latest)
    await refresh()
  }
}

$('connect-btn').addEventListener('click',()=>void command(true))
$('disconnect-btn').addEventListener('click',()=>void command(false))
async function start(){
  try {
    const stored=await chrome.storage.local.get(['bridgeToken','allowTabCapture'])
    if(stored.bridgeToken && !$('token-input').value)$('token-input').value=stored.bridgeToken
    if(typeof stored.allowTabCapture==='boolean')$('audio-perm').checked=stored.allowTabCapture
  }catch{actionError='저장된 설정을 불러오지 못했습니다.'}
  await refresh(true)
  setInterval(()=>void refresh(),1500)
}
void start()
