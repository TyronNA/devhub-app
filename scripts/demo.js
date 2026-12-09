#!/usr/bin/env node
// Demo: binary thật (--headless) + CLI giả có kịch bản (demo-claude.js), dữ liệu mẫu trong tmp — không đụng
// data dir thật, không cần login Claude. Ảnh chụp trong README lấy từ đây.
// Chạy: node scripts/demo.js [target/debug/devhub] [port]   → in URL + passcode, Ctrl-C để dừng.
const {spawn}=require('child_process');const fs=require('fs');const os=require('os');const path=require('path');
const bin=path.resolve(process.argv[2]||'target/debug/devhub');const port=process.argv[3]||'39650';
const tmp=fs.mkdtempSync(path.join(os.tmpdir(),'devhub-demo-'));const data=path.join(tmp,'data');
fs.mkdirSync(path.join(data,'devhub'),{recursive:true});fs.mkdirSync(path.join(tmp,'claude'));
const P=[['w1','Work','api-server'],['w1','Work','web-app'],['w1','Work','mobile-app'],['w2','Personal','blog'],['w2','Personal','dotfiles']];
const projects=P.map(([ws,,name],i)=>{const root=path.join(tmp,'code',name);fs.mkdirSync(root,{recursive:true});return {id:'p'+(i+1),workspaceId:ws,name,rootPath:root,createdAt:1,updatedAt:1};});
fs.writeFileSync(path.join(data,'config.json'),JSON.stringify({passcode:'1234',port:+port,defaultProject:'api-server',cliUpdateCheck:false,notify:'never',
  claude:{executable:path.join(__dirname,'demo-claude.js'),model:'',effort:'',appendSystemPrompt:'',autoCompact:''}}));
fs.writeFileSync(path.join(data,'devhub','workspaces.json'),JSON.stringify({version:1,workspaces:[{id:'w1',name:'Work',createdAt:1,updatedAt:1},{id:'w2',name:'Personal',createdAt:2,updatedAt:2}],projects}));
fs.writeFileSync(path.join(data,'devhub','sessions.json'),JSON.stringify({version:1,sessions:[]}));
const srv=spawn(bin,['--headless','--port',port],{env:{...process.env,DEVHUB_DATA_DIR:data,CLAUDE_CONFIG_DIR:path.join(tmp,'claude')},stdio:['ignore','ignore','pipe']});
const stop=()=>{srv.removeAllListeners('exit');srv.kill('SIGTERM');fs.rmSync(tmp,{recursive:true,force:true});process.exit(0);};
process.on('SIGINT',stop);process.on('SIGTERM',stop);srv.on('exit',c=>{console.error('devhub exited',c);process.exit(1);});
let base;const ready=new Promise(r=>srv.stderr.on('data',d=>{const m=/http:\/\/127\.0\.0\.1:(\d+)/.exec(String(d));if(m&&!base){base='http://127.0.0.1:'+m[1];r();}}));
const msgs=[];let waiters=[];
const waitFor=(pred,ms=8000)=>{const hit=msgs.find(pred);if(hit)return Promise.resolve(hit);return new Promise((res,rej)=>{const t=setTimeout(()=>rej(new Error('timeout')),ms);waiters.push({pred,res:x=>{clearTimeout(t);res(x);}});});};
(async()=>{await ready;
  const login=await fetch(base+'/api/login',{method:'POST',body:JSON.stringify({code:'1234'})});const H={cookie:login.headers.get('set-cookie').split(';')[0]};
  const rd=(await fetch(base+'/api/stream',{headers:H})).body.getReader();let sb='';
  (async()=>{try{while(true){const {value,done}=await rd.read();if(done)break;sb+=Buffer.from(value).toString();let i;while((i=sb.indexOf('\n\n'))>=0){const fr=sb.slice(0,i);sb=sb.slice(i+2);const d=fr.split('\n').filter(l=>l.startsWith('data:')).map(l=>l.slice(5).replace(/^ /,'')).join('\n');if(!d)continue;const x=JSON.parse(d);msgs.push(x);waiters=waiters.filter(w=>{if(w.pred(x)){w.res(x);return false;}return true;});}}}catch{}})();
  const c=(await waitFor(x=>x.type==='hello')).clientId;let seq=0;
  const post=m=>fetch(base+'/api/msg?c='+c,{method:'POST',headers:H,body:JSON.stringify({...m,__id:'d'+(++seq)})});
  await post({type:'ready'});
  // Mỗi chat: mở project → gửi prompt → chờ xong. Chat "deploy" để treo ở thẻ quyền cho ảnh điện thoại.
  for(const [pid,text] of [['p4','Summarize what changed this week'],['p2','Add dark mode to the dashboard cards'],['p1','Add rate limiting to the /login route and run the tests']]){
    msgs.length=0;await post({type:'openProject',projectId:pid});await waitFor(x=>x.type==='draftSelected');
    await post({type:'sendPrompt',text});await waitFor(x=>x.type==='sessionUpdated'&&x.session.status==='done');}
  msgs.length=0;await post({type:'sendPrompt',text:'Looks good, deploy it to staging'});await waitFor(x=>x.type==='permission');
  rd.cancel().catch(()=>{});
  console.log(`Dev Hub demo: http://127.0.0.1:${port}/  passcode 1234  (data: ${tmp}) — Ctrl-C to stop`);
})().catch(e=>{console.error(e);stop();});
