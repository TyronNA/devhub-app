#!/usr/bin/env node
// CLI Codex giả: cùng process cho nhiều lượt; ghi rollout để test resume, context và ảnh.
const fs=require('fs'),path=require('path'),crypto=require('crypto'),readline=require('readline');
const args=process.argv.slice(2),home=process.env.CODEX_HOME;
const log=entry=>{if(process.env.FAKE_CODEX_LOG)fs.appendFileSync(process.env.FAKE_CODEX_LOG,JSON.stringify({...entry,pid:process.pid,home})+'\n')};
const out=o=>process.stdout.write(JSON.stringify(o)+'\n');
log({args});
if(args[0]==='debug'&&args[1]==='models'){out({models:[{slug:'fake-1',display_name:'Fake One',context_window:400000,effective_context_window_percent:50,supported_reasoning_levels:[{effort:'low'},{effort:'ultra'}]}]});process.exit(0);}
if(args[0]!=='app-server')process.exit(2);
let threadId,seq=0,file;
const roll=o=>fs.appendFileSync(file,JSON.stringify({timestamp:new Date().toISOString(),...o})+'\n');
const emit=(method,params)=>out({method,params:{threadId,...params}});
const wait=ms=>new Promise(r=>setTimeout(r,ms));
async function handle(m){
  if(m.id===undefined)return;
  const p=m.params||{},reply=result=>out({id:m.id,result});log({method:m.method,params:p});
  if(m.method==='thread/start'||m.method==='thread/resume'){
    threadId=p.threadId||crypto.randomUUID();
    const dir=path.join(home,'sessions','2026','12','04');fs.mkdirSync(dir,{recursive:true});
    file=path.join(dir,'rollout-test-'+threadId+'.jsonl');
    if(!fs.existsSync(file))roll({type:'session_meta',payload:{id:threadId,cwd:process.cwd()}});
    reply({thread:{id:threadId}});return;
  }
  if(m.method==='thread/compact/start'){
    reply({});emit('thread/status/changed',{status:{type:'active'}});await wait(60);
    emit('thread/tokenUsage/updated',{tokenUsage:{last:{totalTokens:1234},modelContextWindow:400000}});
    emit('turn/completed',{turn:{status:'completed'}});emit('thread/status/changed',{status:{type:'idle'}});return;
  }
  if(m.method==='account/rateLimits/read'){reply({rateLimits:{planType:'plus',primary:{usedPercent:1,windowDurationMins:300,resetsAt:4070908800},secondary:{usedPercent:100,windowDurationMins:10080,resetsAt:4070908800}}});return;}
  if(m.method!=='turn/start'){reply({});return;}
  const turnId='turn-'+(++seq),msgId='reply-'+seq;
  const send=(method,params)=>emit(method,{turnId,...params});
  const prompt=p.input.find(x=>x.type==='text').text;
  const images=p.input.filter(x=>x.type==='localImage');
  roll({type:'event_msg',payload:{type:'item_completed',item:{type:'UserMessage',content:[{type:'text',text:prompt},...images.map(i=>({type:'local_image',path:i.path}))]}}});
  reply({turn:{id:turnId,status:'inProgress'}});
  send('item/started',{item:{type:'commandExecution',id:'cmd',command:'ls'}});
  if(prompt.includes('slow'))await wait(3000);
  send('item/completed',{item:{type:'commandExecution',id:'cmd',command:'ls',aggregatedOutput:'a\nb',exitCode:0}});
  if(prompt.includes('retry'))send('error',{error:{message:'Reconnecting...'},willRetry:true});
  if(prompt.includes('fail')){send('turn/completed',{turn:{id:turnId,status:'failed',error:{message:'model exploded'}}});return;}
  if(prompt.includes('draw')){const g=path.join(home,'generated_images',threadId);fs.mkdirSync(g,{recursive:true});fs.writeFileSync(path.join(g,'ig_1.png'),Buffer.from('iVBORw0KGgo=','base64'));}
  const text='echo: '+prompt;
  send('item/agentMessage/delta',{itemId:msgId,delta:'echo: '});await wait(80);
  send('item/agentMessage/delta',{itemId:msgId,delta:prompt});
  send('item/completed',{item:{type:'agentMessage',id:msgId,text}});
  roll({type:'event_msg',payload:{type:'item_completed',item:{type:'AgentMessage',content:[{type:'Text',text}]}}});
  send('thread/tokenUsage/updated',{tokenUsage:{total:{inputTokens:7*seq},last:{totalTokens:5000},modelContextWindow:400000}});
  roll({type:'event_msg',payload:{type:'token_count',info:{last_token_usage:{total_tokens:5000},model_context_window:400000}}});
  send('turn/completed',{turn:{id:turnId,status:'completed'}});
}
readline.createInterface({input:process.stdin}).on('line',l=>handle(JSON.parse(l)));
