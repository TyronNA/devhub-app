#!/usr/bin/env node
// CLI giả cho scripts/demo.js: nói stream-json như claude thật, trả lời theo kịch bản để ảnh chụp README có
// tool call, diff, vòng quota/context và thẻ quyền — không cần login, không gọi mạng.
const args=process.argv.slice(2);const sid=args[args.indexOf('--session-id')+1]||args[args.indexOf('--resume')+1];
const out=o=>process.stdout.write(JSON.stringify(o)+'\n');const sleep=ms=>new Promise(r=>setTimeout(r,ms));
let buf='',pending=null,n=0;
process.stdin.on('data',d=>{buf+=d;let i;while((i=buf.indexOf('\n'))>=0){const line=buf.slice(0,i);buf=buf.slice(i+1);handle(JSON.parse(line));}});
const say=t=>out({type:'assistant',session_id:sid,message:{id:'m'+(++n),content:[{type:'text',text:t}]}});
const tool=(id,name,input,result)=>{out({type:'assistant',session_id:sid,message:{id:'m'+(++n),content:[{type:'tool_use',id,name,input}]}});
  out({type:'user',session_id:sid,message:{content:[{type:'tool_result',tool_use_id:id,content:result}]}});};
function done(used){const now=Date.now()/1000;
  out({type:'rate_limit_event',rate_limit_info:{unifiedWindows:{five_hour:{utilization:0.34,resetsAt:now+2.1*3600},seven_day:{utilization:0.58,resetsAt:now+3.4*86400}}}});
  out({type:'result',session_id:sid,usage:{input_tokens:1200,output_tokens:640,cache_read_input_tokens:used},modelUsage:{'claude-opus':{contextWindow:200000,inputTokens:used}},total_cost_usd:0.12});}
const SCRIPTS=[
  [/rate limit/i,async()=>{
    say("I'll look at how `/login` is wired before touching it.");await sleep(150);
    tool('t1','Read',{file_path:'src/routes/auth.rs'},'pub fn routes() -> Router {\n    Router::new().route("/login", post(login))\n}');await sleep(150);
    tool('t2','Edit',{file_path:'src/routes/auth.rs'},'The file src/routes/auth.rs has been updated.');await sleep(150);
    tool('t3','Bash',{command:'cargo test auth'},'running 12 tests\n............\ntest result: ok. 12 passed; 0 failed');
    say('Done. `/login` now allows **5 attempts per minute per IP**, then answers `429` with a `Retry-After` header.\n\n| Change | Where |\n|---|---|\n| Token bucket per IP | `src/routes/auth.rs` |\n| New test for the 6th attempt | `tests/auth.rs` |\n\nAll 12 auth tests pass.');
    done(46000);}],
  [/deploy/i,async()=>{
    say('Tests are green. Deploying to staging needs your OK:');
    pending={id:'req-'+Date.now()};out({type:'control_request',request_id:pending.id,request:{subtype:'can_use_tool',tool_name:'Bash',input:{command:'./scripts/deploy.sh staging',description:'Deploy the current build to staging'}}});}],
  [/dark mode/i,async()=>{
    say('The header already reads `prefers-color-scheme`, so only the cards need tokens.');
    tool('t4','Edit',{file_path:'web/src/styles/cards.css'},'The file web/src/styles/cards.css has been updated.');
    say('Cards now follow the system theme. Screenshot of both themes is in the PR description.');done(21000);}],
  [/.*/,async()=>{say('Here is a short summary of the changes since last week:\n\n- 3 PRs merged\n- 1 flaky test fixed\n- nothing pending review');done(9000);}],
];
function handle(m){
  if(m.type==='control_response'){if(pending&&m.response.request_id===pending.id){pending=null;say(m.response.response.behavior==='allow'?'Deployed to staging.':'Skipped the deploy.');done(52000);}return;}
  if(m.type!=='user')return;const text=m.message.content[0].text;
  out({type:'system',subtype:'init',session_id:sid,model:'claude-opus-demo',slash_commands:['compact','review']});
  SCRIPTS.find(([re])=>re.test(text))[1]();}
