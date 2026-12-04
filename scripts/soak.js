// Soak: binary release --headless trên BẢN SAO sessions/workspaces thật (transcript thật chỉ được đọc),
// mở/đóng client + session lặp lại, in RSS theo thời gian. Phẳng sau warm-up = không leak.
// Chạy: node scripts/soak.js target/release/devhub [vòng]
const {spawn,execSync}=require('child_process');const fs=require('fs');const os=require('os');const path=require('path');
const bin=path.resolve(process.argv[2]||'target/release/devhub');const N=Number(process.argv[3]||400);
const real=path.join(os.homedir(),'Library/Application Support/devhub');
const tmp=fs.mkdtempSync(path.join(os.tmpdir(),'devhub-soak-'));const data=path.join(tmp,'data');fs.mkdirSync(path.join(data,'devhub'),{recursive:true});
for(const f of ['sessions.json','sessions-archive.json','workspaces.json'])if(fs.existsSync(path.join(real,'devhub',f)))fs.copyFileSync(path.join(real,'devhub',f),path.join(data,'devhub',f));
const cfg=JSON.parse(fs.readFileSync(path.join(real,'config.json'),'utf8'));
Object.assign(cfg,{passcode:'1234',port:0,lan:false,cliUpdateCheck:false,notify:'off',agents:[],vpn:[]});
fs.writeFileSync(path.join(data,'config.json'),JSON.stringify(cfg));
const srv=spawn(bin,['--headless','--port','0'],{env:{...process.env,DEVHUB_DATA_DIR:data}});
let base;const ready=new Promise(r=>srv.stderr.on('data',d=>{const m=/http:\/\/127\.0\.0\.1:(\d+)/.exec(String(d));if(m&&!base){base='http://127.0.0.1:'+m[1];r();}}));
const rss=()=>Number(execSync(`ps -o rss= -p ${srv.pid}`).toString().trim())/1024;
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
function client(H){
  return new Promise(async res=>{
    const ac=new AbortController();const r=await fetch(base+'/api/stream',{headers:H,signal:ac.signal});const rd=r.body.getReader();let buf='';const waiters=[];let id;
    (async()=>{try{while(true){const {value,done}=await rd.read();if(done)break;buf+=Buffer.from(value).toString();let i;while((i=buf.indexOf('\n\n'))>=0){const d=buf.slice(0,i).split('\n').filter(l=>l.startsWith('data:')).map(l=>l.slice(5).replace(/^ /,'')).join('\n');buf=buf.slice(i+2);if(!d)continue;const x=JSON.parse(d);(api.log=api.log||[]).push(x.type+(x.message?':'+x.message:''));if(x.type==='hello'){id=x.clientId;res(api);}for(const w of waiters.splice(0))if(!w(x))waiters.push(w);}}}catch{}})();
    const api={post:m=>fetch(base+'/api/msg?c='+id,{method:'POST',headers:H,body:JSON.stringify({...m,__id:Math.random().toString(36)})}),
      wait:(pred,ms=15000)=>new Promise(ok=>{const t=setTimeout(()=>ok(null),ms);waiters.push(x=>{if(pred(x)){clearTimeout(t);ok(x);return true;}return false;});}),
      close:()=>{ac.abort();}};
  });
}
(async()=>{
  await ready;const login=await fetch(base+'/api/login',{method:'POST',body:JSON.stringify({code:'1234'})});const H={cookie:login.headers.get('set-cookie').split(';')[0]};
  await sleep(4000);
  const list=(await (await fetch(base+'/api/sessions?limit=80',{headers:H})).json()).sessions.slice(0,60);
  console.log(`sessions: ${list.length}, start RSS ${rss().toFixed(1)} MB`);
  const keep=await client(H);// một client sống suốt (như cửa sổ desktop)
  // Đo độ trễ actor: hub kẹt thì /api/debug/stats (một Cmd) trễ theo.
  let stall=0;(async()=>{for(;;){const t=Date.now();try{await fetch(base+'/api/debug/stats',{headers:H});}catch{return;}const d=Date.now()-t;if(d>500){stall++;console.log(`  hub trễ ${d} ms lúc ${new Date().toISOString().slice(11,19)}`);}await sleep(500);}})();
  const conns=()=>{try{return execSync(`lsof -nP -a -p ${srv.pid} -iTCP -sTCP:ESTABLISHED`).toString().trim().split('\n').length-1;}catch{return 0;}};
  for(let round=1;round<=2;round++){
  let slow=0,miss=0;const t0=Date.now();
  for(let i=0;i<N;i++){
    const s=list[i%list.length];const c=await client(H);
    // Đăng ký chờ TRƯỚC khi gửi: session đã có trong buffer trả lời ngay, nhanh hơn cả lúc POST resolve.
    const t=Date.now();const w=c.wait(x=>x.type==='sessionSelected');await c.post({type:'openSession',provider:s.provider,id:s.nativeSessionId});
    const got=await w;const dt=Date.now()-t;if(!got){miss++;console.log(`  lỗi mở ${s.provider} ${s.nativeSessionId} [${s.status}] nhận: ${c.log.join(', ')}`);}else if(dt>1000){slow++;console.log(`  chậm ${dt} ms ${s.provider} ${s.nativeSessionId}`);}
    if(i%10===0){await fetch(base+'/api/sessions?limit=200',{headers:H});await keep.post({type:'openSession',provider:s.provider,id:s.nativeSessionId});}
    if(i%40===0)await fetch(base+'/api/ports',{headers:H});
    c.close();
    if(i%50===49){await sleep(300);console.log(`#${i+1}  RSS ${rss().toFixed(1)} MB  (${((Date.now()-t0)/1000).toFixed(0)} s, mở chậm>1s: ${slow}, lỗi: ${miss})`);}
  }
  const st=async()=>JSON.stringify(await (await fetch(base+'/api/debug/stats',{headers:H})).json());
  console.log(`vòng ${round} xong: RSS ${rss().toFixed(1)} MB, TCP mở ${conns()} ${await st()}`);
  await sleep(35000);console.log(`idle 35 s: RSS ${rss().toFixed(1)} MB, TCP mở ${conns()} ${await st()}`);
  }
  keep.close();srv.kill('SIGINT');await new Promise(r=>srv.on('exit',r));fs.rmSync(tmp,{recursive:true,force:true});process.exit(0);
})();
