#!/usr/bin/env node
// CLI giả nói stream-json như claude thật: mỗi dòng user → init, delta, assistant, result.
// Prompt chứa "perm" ⇒ hỏi quyền trước khi trả lời; "slow" ⇒ ngủ 3s (để thử cancel/queue).
const args=process.argv.slice(2);const sid=args[args.indexOf('--session-id')+1]||args[args.indexOf('--resume')+1];
const out=o=>process.stdout.write(JSON.stringify(o)+'\n');
// Lần gọi đặt tên (src/claude/label.rs): một phát, đọc hết stdin. Tin cuối có dấu hỏi ⇒ đang đợi người dùng.
if(args.includes('--no-session-persistence')){const d=require('fs').readFileSync(0,'utf8'),last=d.split('AI (TIN CUỐI): ')[1]||'',ask=/\?/.test(last);
  process.stdout.write(JSON.stringify({result:JSON.stringify({name:'Việc '+args[args.indexOf('--model')+1],ask:ask?'?':'',need:ask,done:'xong rồi',left:'còn nữa',reply:['gửi cả hai'],line:d.includes('Tên cũ: ')?'có tên cũ':'chưa có tên cũ'})}));process.exit(0);}
if(!args.includes('--setting-sources'))require('fs').appendFileSync(process.env.FAKE_LOG||'/dev/null',JSON.stringify({pid:process.pid,args})+'\n');
let buf='',pending=null,n=0;
process.stdin.on('data',d=>{buf+=d;let i;while((i=buf.indexOf('\n'))>=0){const line=buf.slice(0,i);buf=buf.slice(i+1);handle(JSON.parse(line));}});
function reply(text){n++;
  out({type:'system',subtype:'init',session_id:sid,model:'claude-fake-1',slash_commands:['compact','review']});
  out({type:'stream_event',session_id:sid,event:{type:'content_block_delta',delta:{type:'text_delta',text:'echo: '}}});
  out({type:'stream_event',session_id:sid,event:{type:'content_block_delta',delta:{type:'text_delta',text:text}}});
  out({type:'assistant',session_id:sid,message:{id:'m'+n,content:[{type:'text',text:'echo: '+text}]}});
  out({type:'result',session_id:sid,usage:{input_tokens:10,output_tokens:5},total_cost_usd:0.01});}
function handle(m){
  if(m.type==='control_response'){if(pending&&m.response.request_id===pending.id){const t=pending.text;pending=null;reply(t+' ['+m.response.response.behavior+']');}return;}
  if(m.type==='control_request'&&m.request.subtype==='get_usage'&&m.request_id==='devhub-quota'){out({type:'control_response',response:{subtype:'success',request_id:m.request_id,response:{subscription_type:'team',rate_limits:{five_hour:{utilization:38,resets_at:'2099-01-01T00:00:00Z'},seven_day:{utilization:95,resets_at:'2099-01-02T00:00:00Z'}}}}});return;}
  if(m.type!=='user')return;const text=m.message.content[0].text;
  if(text.includes('perm')){pending={id:'req-'+Date.now(),text};out({type:'control_request',request_id:pending.id,request:{subtype:'can_use_tool',tool_name:'Bash',input:{command:'rm -rf /tmp/x'}}});return;}
  if(text.includes('slow')){setTimeout(()=>reply(text),3000);return;}
  reply(text);}
