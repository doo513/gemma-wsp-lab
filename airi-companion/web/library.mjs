// Local-only history browser. Do not turn observations into personal notes.
import {formatClock} from './companion-session.mjs'

const $ = sel=>document.querySelector(sel)
const esc = value=>String(value??'').replace(/[&<>"']/gu,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]))
const when = at=>at?new Date(at).toLocaleString('ko-KR',{month:'short',day:'numeric',hour:'2-digit',minute:'2-digit'}):'이전 버전'
const opNames={note:'새 기억',candidate:'보관 후보',approve:'승인',edit:'수정',forget:'삭제'}
const tag={observation:'관찰',tool_result:'도구',asr:'음성 · 자동 전사',caption:'자막',visual_interpretation:'화면 해석',start:'시청 시작',gap:'입력 공백',change:'상태 변화'}
const role=m=>m.role==='user'?'나':'AIRI'
const actions=(title,html)=>`<header class="lib-section"><strong>${title}</strong>${html}</header>`
const button=(id,title,code='',cls='')=>`<button type="button" class="btn sm ${cls}" data-lib="${id}" data-key="${esc(code)}">${title}</button>`
const empty=t=>`<div class="lib-empty">${t}</div>`

export function createLibrary({invoke,episode,state,notify,activate,flush,removeSession,exportSession}){
  const call=(op,data={})=>invoke('library',{op,data})
  let active,info,page='threads',cursors=[],saving=Promise.resolve(),filter='',working=false,revision=0
  const dialog=$('#library')
  dialog.addEventListener('close',()=>{revision++;dialog.innerHTML=''})
  const current=()=>info
  const title=()=>{ $('#thread-title').textContent=current()?.title||'새 대화' }
  function messages(){
    const items=info.messages.slice().reverse().map((m,i)=>{
      const idx=info.messages.length-1-i
      const origin=m.origin==='study'?' · 자동 평가':m.proactive?' · 먼저 한 말':''
      return `<article class="lib-item"><div class="lib-meta"><strong>${role(m)}${origin}</strong><span>${when(m.at)}</span>
        ${m.role==='user'&&m.origin!=='study'?button('candidate','기억 후보로',idx):''}</div>
        <div class="lib-content">${esc(m.content)}</div>${m.hasDetail?`<details data-message="${esc(m.id)}"><summary>입력 근거 및 도구 기록</summary><pre>불러오는 중…</pre></details>`:''}</article>`
    }).join('')
    return actions('대화 기록 · 이 페이지 '+info.messages.length,button('jsonl','대화 JSONL')+button('clear','기록 비우기'))+(items||empty('이 대화에서 주고받은 메시지가 없습니다.'))+more()
  }
  const more=()=>'<div class="lib-pages">'+(cursors.length?button('back','최근 쪽'):'')+(info.next!=null?button('more','이전 쪽'):'')+'</div>'
  function recordDetails(e){
    const r=e.record
    if(!r)return e.legacy?'<small> · 이전 기록</small>':''
    const assets=e.assets||[]
    const ready=assets.filter(item=>item.state==='available').length
    const assetHint=assets.length ? (ready?' · 원본 '+ready+'/'+assets.length+'장 보관 중':' · 원본 없음') : ''
    const axis={watch:'관찰 경과',media:'영상 위치',run:'작업 경과'}[r.time?.position?.axis]||''
    const delay=r.time?.eventAtMs==null?null:r.time.recordedAtMs-r.time.eventAtMs
    const timing=Number.isFinite(delay)&&delay>=0?' · 기록까지 '+(delay/1000).toFixed(1)+'초':''
    return '<details><summary>'+esc((axis||'기록')+timing+assetHint)+' · 근거 보기</summary><pre>'+
      esc(JSON.stringify({기록:r,원본상태:assets,연결기록:e.related||[]},null,2))+'</pre></details>'
  }
  function session(){
    const all=info.events||[]
    const runs=new Map()
    for(const e of [...(info.runs||[]),...all]) if(e.appOrUrl?.includes('#run-')){
      const r=e.appOrUrl
      if(!runs.has(r))runs.set(r,when(e.observedAtMs)+' · '+r.split('#')[0])
      if(e.eventType==='start')runs.set(r,when(e.observedAtMs)+' · '+e.summary.slice(0,44))
    }
    const rows=all.filter(e=>(!filter||e.appOrUrl===filter))
    return actions('세션 메모리 · 이 페이지 '+rows.length,button('export','Markdown')+button('jsonl','세션 JSONL')+button('remove','세션 기억 삭제'))+
      '<p class="hint">현재 대화의 시청 회차와 활동입니다. 원음·이미지는 저장하지 않습니다. 세션 파일은 마지막 변경 후 7일이 지나면 정리됩니다.</p>'+
      `<select aria-label="시청 회차" id="run-choice"><option value="">모든 회차와 도구</option>${[...runs].map(([id,t])=>`<option value="${esc(id)}" ${id===filter?'selected':''}>${esc(t)}</option>`).join('')}</select>`+
      (rows.map(e=>`<article class="lib-item"><div class="lib-meta"><strong>${esc(tag[e.eventType]||e.eventType)}</strong>
      ${e.mediaPositionMs!=null?formatClock(e.mediaPositionMs):''}<span>${when(e.observedAtMs)}</span></div>
      <div class="lib-content">${esc(e.summary)}</div><small>${esc((e.evidence||[]).join(' · '))} ${e.playbackGen?' · 구간 '+e.playbackGen:''}</small>${recordDetails(e)}</article>`).join('')||
      empty('시청과 작업을 시작하면 시간순으로 기록됩니다.'))+more()
  }
  function notes(){
    const pins=(state.settings.userProfile||[]).map(t=>`<article class="lib-item"><small>고정 사용자 메모 · 설정에서 편집</small><div class="lib-content">${esc(t)}</div></article>`).join('')
    return actions('장기 메모리',button('jsonl','승인 메모 JSONL')+button('add','＋ 직접 추가','','primary'))+
      '<p class="hint">승인한 기억만 새 대화에 사용합니다. 대화 기록에서 내 메시지를 후보로 지정할 수 있습니다.</p>'+
      `<label class="lib-meta"><input type="checkbox" id="auto-notes" ${localStorage.getItem('airi-note-suggestions')==='on'?'checked':''}>일반 대화가 끝나면 로컬에서 기억 후보 추천 · 승인 전에는 미사용</label>`+
      '<div id="note-editor"></div>'+pins+
      (info.notes.map(n=>`<article class="lib-item"><div class="lib-meta"><strong>${n.approved?'승인됨':'승인 대기'}</strong><span>${when(n.at)} · ${esc(n.origin)} · v${n.version}</span></div>
      <div class="lib-content">${esc(n.text)}</div><div class="lib-meta">${n.approved?'':button('approve','승인',n.id,'primary')}${button('edit','수정',n.id)}${button('forget','삭제',n.id)}</div></article>`).join('')||
      empty('직접 추가하거나 승인한 기억이 없습니다.'))+
      `<details><summary>변경 기록 · 최근 ${info.log.length}건</summary>${info.log.map(l=>`<p class="hint">${when(l.at)} · #${l.mid} · ${esc(opNames[l.op])}</p>`).join('')}</details>`
  }
  function render(){
    const pages={threads:['대화 세션',()=>actions('저장된 대화',button('new','＋ 새 대화','','primary'))+
      info.threads.map(t=>`<button type="button" class="lib-thread ${t.id===active?'current':''}" data-lib="select" data-key="${esc(t.id)}">
      <span>${esc(t.title)}</span><small>${t.id===active?'현재 · ':''}${t.count}개 · ${when(t.updated)}</small></button>`).join('')],
      session:['세션 메모리',session],notes:['장기 메모리',notes],messages:['대화 기록',messages]}
    dialog.innerHTML=`<header class="lib-top"><div><small>AIRI / 기록 보관함</small><h2>${esc(current()?.title)}</h2></div>${button('rename','이름 변경')}${button('refresh','새로고침')}${button('exit','닫기')}</header>
      <nav>${Object.entries(pages).map(([k,[label]])=>button(k,label,'',page===k?'primary-soft active':'')).join('')}</nav>
      <div class="lib-scroll">${pages[page][1]()}${['threads','notes'].includes(page)?more():''}</div><div id="lib-status" role="status"></div>`
    if(!dialog.open)dialog.showModal()
    $('#run-choice')?.addEventListener('change',ev=>{void show('session',[],ev.target.value).catch(notify)})
    for(const detail of dialog.querySelectorAll('details[data-message]')){
      detail.addEventListener('toggle',async()=>{
        if(!detail.open||detail.dataset.loaded)return
        try{
          const text=await call('detail',{id:active,message:detail.dataset.message})
          detail.querySelector('pre').textContent=text
          detail.dataset.loaded='1'
        }catch(e){detail.querySelector('pre').textContent=String(e)}
      })
    }
    $('#auto-notes')?.addEventListener('change',e=>localStorage.setItem('airi-note-suggestions',e.target.checked?'on':'off'))
    title()
  }
  function editor(op,id,body){
    const form=document.createElement('form')
    form.className='lib-editor'
    form.innerHTML=`<textarea aria-label="내용" maxlength="${op==='rename'?60:400}" rows="${op==='rename'?1:3}" required placeholder="기억할 내용을 입력해 주세요">${esc(body)}</textarea>
      <div><button class="btn primary sm">저장</button> ${button('refresh','취소')}</div>`
    ;(op==='rename'?$('.lib-scroll'):$('#note-editor')).prepend(form)
    form.querySelector('textarea').focus()
    form.onsubmit=async ev=>{
      ev.preventDefault()
      try{await call(op,{id:active,mid:id,text:form.querySelector('textarea').value});await show(page)}
      catch(e){$('#lib-status').textContent=String(e)}
    }
  }
  async function show(next='threads',stack=[],run=''){
    const rev=++revision
    await saving;await flush()
    const cursor=stack.at(-1)
    const data=await call('list',{page:next,filter:run,before:cursor,offset:cursor})
    if(rev!==revision||data.id!==active)return
    if(stack.length&&next==='session')data.runs=info.runs
    info=data;page=next;cursors=stack;filter=run;render()
  }
  async function change(op,id){
    if(working)return
    if(op!=='open'&&(state.busy||state.proactiveBusy)){notify('응답을 중단하거나 끝난 뒤 전환하세요.');return}
    revision++;working=true;state.switching=true
    try{
      await saving;await flush()
      if(op!=='open') await invoke('agent_cancel',{requestId:null,reset:true})
      const snapshot=await call(op,{id})
      active=snapshot.id;info=snapshot
      await activate(snapshot)
      title();dialog.close()
    }finally{working=false;state.switching=false}
  }
  async function action(op,key){
    if(['threads','session','notes','messages'].includes(op))return show(op)
    if(op==='new'||op==='select') return op==='select'&&key===active?dialog.close():change(op,key)
    if(op==='exit')return dialog.close()
    if(op==='rename')return editor(op,null,current()?.title)
    if(op==='refresh')return show(page)
    if(op==='more'&&info.next!=null)return show(page,[...cursors,info.next],filter)
    if(op==='back')return show(page,cursors.slice(0,-1),filter)
    if(op==='export')return exportSession()
    if(op==='jsonl'){
      const section=page,id=active
      await saving;await flush()
      if(id!==active||section!==page)return
      const result=await call('export_jsonl',{id,page:section})
      if(dialog.open&&page===section)$('#lib-status').textContent=result.count+'건 저장 · '+result.path
      return
    }
    if(op==='remove'||op==='clear'||op==='forget'){
      const prompt=op==='clear'?'현재 대화의 메시지만 비울까요?':op==='remove'?'현재 대화의 관찰·발화 기록을 삭제할까요?':'이 장기 기억을 삭제할까요?'
      const slot=$('#lib-status')
      slot.innerHTML=prompt+' '+button('confirm','삭제','','danger')+' '+button('refresh','취소')
      slot.querySelector('[data-lib="confirm"]').onclick=async e=>{
        e.stopPropagation()
        try{
          if(op==='remove')await removeSession()
          else if(op==='clear'){if(state.busy)throw Error('답변 완료 후 삭제하세요.');await saving;await call('clear',{id:active});state.messages=[];episode.resetDialogueHistory();state.toneFloorIndex=0;activate(null)}
          else await call(op,{mid:Number(key)})
          await show(page)
        }catch(err){slot.textContent=String(err)}
      }
      return
    }
    if(op==='add'||op==='edit')return editor(op==='edit'?'edit':'note',Number(key),info.notes.find(n=>n.id===Number(key))?.text||'')
    if(op==='candidate'){await call(op,{text:info.messages[Number(key)].content,message:info.messages[Number(key)].id});return show('notes')}
    if(op==='approve'){await call(op,{mid:Number(key)});return show(page)}
  }
  document.addEventListener('click',e=>{
    const btn=e.target.closest('[data-lib]')
    if(btn)void action(btn.dataset.lib,btn.dataset.key).catch(err=>{if(dialog.open)$('#lib-status').textContent=String(err);else notify(String(err))})
  })
  return {
    open:()=>change('open'),
    suggest(mid){
      const sid=active
      setTimeout(async()=>{
        if(sid!==active || state.switching || state.busy || state.beatBusy || state.extBridge?.connected || state.share ||
            state.desktopWork || localStorage.getItem('airi-note-suggestions')!=='on')return
        if(await invoke('suggest_memory',{sid,mid}).catch(()=>false))notify('장기 메모리에서 새 기억 후보를 검토할 수 있습니다.')
      },3500)
    },
    save(){
      if(state.messages.length>100 && state.messages.slice(0,20).every(m=>m.id)){
        state.messages.splice(0,20)
        state.toneFloorIndex=Math.max(0,state.toneFloorIndex-20)
        const container=$('#messages')
        while(container.children.length>state.messages.length)container.firstElementChild.remove()
      }
      const items=state.messages.filter(m=>!m.id)
      for(const m of items){
        m.id=crypto.randomUUID();m.at??=Date.now();m.run??=episode.current?.episodeId||''
        m.origin??=m.proactive?'proactive':'chat'
        if(m.role==='user'&&current()?.title==='새 대화'){current().title=m.content.slice(0,36);title()}
      }
      if(!items.length)return saving
      const id=active
      saving=saving.then(()=>call('append',{id,items})).catch(e=>{for(const m of items)delete m.id;notify('대화 기록 저장 실패 · '+String(e))})
      return saving
    }
  }
}
