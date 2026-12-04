#!/usr/bin/env node
// CLI giả nói đúng `codex exec --json` + `codex app-server` (JSON-RPC) + `codex debug models`.
// Ghi rollout dạng hiện tại vào $CODEX_HOME/sessions để Dev Hub đọc lại transcript/context.
// Prompt chứa: "slow" → ngủ 3s; "fail" → turn.failed + exit 1; "retry" → `error` rồi vẫn xong; "draw" → sinh ảnh.
const fs=require('fs');const path=require('path');const crypto=require('crypto');
const args=process.argv.slice(2);const home=process.env.CODEX_HOME;
if(process.env.FAKE_CODEX_LOG)fs.appendFileSync(process.env.FAKE_CODEX_LOG,JSON.stringify({args,home,cwd:process.cwd()})+'\n');
const out=o=>process.stdout.write(JSON.stringify(o)+'\n');
if(args[0]==='debug'&&args[1]==='models'){out({models:[{slug:'fake-1',display_name:'Fake One',context_window:400000,effective_context_window_percent:50,supported_reasoning_levels:[{effort:'low'},{effort:'ultra'}]}]});process.exit(0);}
if(args[0]==='app-server'){
  let buf='';process.stdin.on('data',d=>{buf+=d;let i;while((i=buf.indexOf('\n'))>=0){const l=buf.slice(0,i);buf=buf.slice(i+1);if(!l.trim())continue;const m=JSON.parse(l);
    if(m.id===undefined)continue;out({jsonrpc:'2.0',id:m.id,result:{}});
    if(m.method==='thread/resume')out({jsonrpc:'2.0',method:'thread/status/changed',params:{threadId:m.params.threadId,status:{type:'idle'}}});
    if(m.method==='thread/compact/start'){const t=m.params.threadId;
      setTimeout(()=>{out({jsonrpc:'2.0',method:'thread/status/changed',params:{threadId:t,status:{type:'active'}}});
        out({jsonrpc:'2.0',method:'thread/tokenUsage/updated',params:{threadId:t,tokenUsage:{last:{totalTokens:1234},total:{totalTokens:99999},modelContextWindow:400000}}});
        out({jsonrpc:'2.0',method:'turn/completed',params:{threadId:t,turn:{status:'completed'}}});
        out({jsonrpc:'2.0',method:'thread/status/changed',params:{threadId:t,status:{type:'idle'}}});},200);}
  }});
  return;
}
if(args[0]!=='exec'){process.exit(2);}
const ri=args.indexOf('resume');const id=ri>=0?args[ri+1]:crypto.randomUUID();
const images=[];for(let i=0;i<args.length;i++)if(args[i]==='-i')images.push(args[i+1]);
const dir=path.join(home,'sessions','2026','12','04');fs.mkdirSync(dir,{recursive:true});
const existing=fs.readdirSync(dir).find(n=>n.includes(id));
const file=path.join(dir,existing||`rollout-2026-12-04T10-00-00-${id}.jsonl`);
const now=()=>new Date().toISOString();const roll=o=>fs.appendFileSync(file,JSON.stringify({timestamp:now(),...o})+'\n');
let prompt='';process.stdin.on('data',d=>prompt+=d);process.stdin.on('end',async()=>{
  if(!existing)roll({type:'session_meta',payload:{id,cwd:process.cwd()}});
  out({type:'thread.started',thread_id:id});
  roll({type:'event_msg',payload:{type:'item_completed',item:{type:'UserMessage',content:[{type:'text',text:prompt},...images.map(p=>({type:'local_image',path:p}))]}}});
  out({type:'turn.started'});
  out({type:'item.started',item:{id:'c1',type:'command_execution',command:'ls'}});
  if(/slow/.test(prompt))await new Promise(r=>setTimeout(r,3000));
  out({type:'item.completed',item:{id:'c1',type:'command_execution',command:'ls',aggregated_output:'a\nb',exit_code:0}});
  if(/retry/.test(prompt))out({type:'error',message:'Reconnecting... 1/5'});
  if(/fail/.test(prompt)){out({type:'turn.failed',error:{message:'model exploded'}});process.stderr.write('boom\n');process.exit(1);}
  if(/draw/.test(prompt)){const g=path.join(home,'generated_images',id);fs.mkdirSync(g,{recursive:true});fs.writeFileSync(path.join(g,'ig_1.png'),Buffer.from('iVBORw0KGgo=','base64'));}
  const text=`echo: ${prompt}${images.length?` [${images.length} img]`:''}`;
  out({type:'item.completed',item:{id:'m1',type:'agent_message',text}});
  roll({type:'event_msg',payload:{type:'item_completed',item:{type:'AgentMessage',content:[{type:'Text',text}]}}});
  roll({type:'event_msg',payload:{type:'token_count',info:{last_token_usage:{total_tokens:5000},total_token_usage:{input_tokens:7},model_context_window:400000}}});
  out({type:'turn.completed',usage:{input_tokens:7,cached_input_tokens:2,output_tokens:3}});
});
