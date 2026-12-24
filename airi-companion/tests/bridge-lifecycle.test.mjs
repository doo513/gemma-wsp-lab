import test from 'node:test'
import assert from 'node:assert/strict'
import vm from 'node:vm'
import {readFileSync} from 'node:fs'

// Exercise the extension's real listeners. Chrome dispatches close after close() returns.
function offscreen() {
  const sockets=[],timeouts=new Map(),events=[]
  let receive
  class Socket {
    static OPEN=1
    constructor(){sockets.push(this);this.handlers={};this.sent=[]}
    addEventListener(name, fn){this.handlers[name]=fn}
    send(data){this.sent.push(JSON.parse(data))}
    close(){this.readyState=2}
    message(data){this.handlers.message({data:JSON.stringify(data)})}
    accept(){this.readyState=1;this.handlers.open();this.message({type:'hello_ack',ok:true})}
  }
  const chrome={runtime:{onMessage:{addListener(fn){receive=fn}},
    async sendMessage(msg){events.push(msg)}}}
  vm.runInNewContext(readFileSync(new URL('../extension/offscreen.js',import.meta.url),'utf8'),{
    chrome,WebSocket:Socket,document:{createElement:()=>({getContext:()=>({})})},
    setTimeout(fn,delay){timeouts.set(fn,delay);return fn},clearTimeout(id){timeouts.delete(id)},
    setInterval(){},clearInterval(){},
  })
  const send=(command,data)=>receive({target:'offscreen',command,...data},{},()=>{})
  function connect(){send('connect',{token:'test'});const s=sockets.at(-1);s.accept();return s}
  return {connect,send,sockets,timeouts,events}
}

test('late events on the replaced socket cannot disconnect or restart its replacement',()=>{
  const env=offscreen()
  const first=env.connect()
  const second=env.connect()
  first.handlers.close()
  assert.equal(env.timeouts.size,0,'stale close must not schedule a reconnect')
  first.handlers.error()
  first.message({type:'disconnect',reason:'replaced_by_new_connection'})
  assert.equal(env.events.at(-1).wsStatus.connected,true)
  env.send('send_packet',{packet:{type:'media_state',positionMs:3250}})
  assert.equal(second.sent.at(-1).positionMs,3250)
  assert.equal(second.readyState,1)
})

test('a real transport loss retries once and an explicit disconnect cancels retries',()=>{
  const env=offscreen()
  const socket=env.connect()
  socket.handlers.close()
  assert.deepEqual([...env.timeouts.values()],[1000])
  const retry=[...env.timeouts.keys()][0]
  retry()
  assert.equal(env.sockets.length,2)
  const next=env.sockets[1]
  next.accept()
  env.send('disconnect')
  next.handlers.close()
  assert.equal(env.timeouts.size,0)
  assert.equal(env.events.at(-1).wsStatus.connected,false)
})
