const fs=require('fs'),path=require('path'),os=require('os'),vm=require('vm');
const now=Date.parse('2026-12-25T15:07:00Z'), id='12345678-1234-1234-1234-123456789012';
class Clock extends Date {constructor(...a){super(...(a.length?a:[now]));}static now(){return now;}}
const root=fs.mkdtempSync(path.join(process.cwd(),'agy-fixture-'));
const unknown={state:'unknown',source:'no-provider-data',exhausted:false,lastSuccessAt:null,officialApi:null};
const step=(type,extra={},age=1000)=>({type,status:'DONE',created_at:new Date(now-age).toISOString(),...extra});
const cases=[];
function scenario(name,steps=null,extra={},rows=[],provider=unknown,config={}) {
 const home=path.join(root,String(cases.length)),base=path.join(home,'.gemini','antigravity-cli');fs.mkdirSync(base,{recursive:true});
 const files={...(steps===null?{}:{[`brain/${id}/.system_generated/logs/transcript.jsonl`]:steps.map(s=>typeof s==='string'?s:JSON.stringify(s)).join('\n')+'\n'}),...extra};
 for(const [file,text] of Object.entries(files)){const p=path.join(base,file);fs.mkdirSync(path.dirname(p),{recursive:true});fs.writeFileSync(p,text);}
 if(rows.length)fs.writeFileSync(path.join(base,'conversation_summaries.db'),'fixture');
 const fsmock={...fs,statSync(p){const st=fs.statSync(p);return new Proxy(st,{get(t,k){return k==='mtimeMs'?now:k==='birthtimeMs'?1:Reflect.get(t,k);}})}};
 const module={exports:{}};
 const req=k=>k==='fs'?fsmock:k==='os'?{...os,homedir:()=>home}:k==='./tokenWeights'?require('../../../../src/collectors/tokenWeights'):k==='./agyQuotaStatus'?{createAgyQuotaStatusReader:()=>()=>provider}:k==='node:sqlite'?{DatabaseSync:class{prepare(){return{all:()=>rows}}close(){}}}:require(k);
 vm.runInNewContext(fs.readFileSync('src/collectors/agyCollector.js','utf8'),{require:req,module,exports:module.exports,Date:Clock,Buffer,console});
 cases.push({name,now,id,files,rows,provider,config,expected:module.exports.collectAgyData(config),transcript:steps===null?null:module.exports.parseTranscript(base,id)});
}
scenario('empty');
scenario('tokens',[step('USER_INPUT',{content:'<USER_REQUEST>  Revisá el port </USER_REQUEST>'}),step('PLANNER_RESPONSE',{content:' Listo\n con cambios ',input_tokens:100,cache_read_tokens:200,output_tokens:10,thinking:'**Antes** y **Chequeo final**'})],{'settings.json':JSON.stringify({model:'Argon',gcp:{project:'demo',location:'us'}}),'history.jsonl':JSON.stringify({conversationId:id,workspace:'E:\\Repo',display:'Historia',timestamp:now})+'\n'});
scenario('thinking',[step('PLANNER_RESPONSE',{thinking:'**Preparando**'})]);
scenario('thinking-old',[step('PLANNER_RESPONSE',{thinking:'**Preparando**'},700000)]);
scenario('ask',[step('PLANNER_RESPONSE',{tool_calls:[{name:'ask_question',args:{questions:[{question:'¿Seguimos?'}]}}]})]);
scenario('tool',[step('PLANNER_RESPONSE',{tool_calls:[{name:'run_command',args:{CommandLine:'cargo test --offline'}}]})]);
scenario('background',[step('GENERIC',{content:'Tool is running as a background task with task id: bg1\nTask Description: compilación'}),step('PLANNER_RESPONSE',{content:'Espero',input_tokens:10})]);
scenario('daemon',[step('PLANNER_RESPONSE',{tool_calls:[{name:'run_command',args:{IsDaemon:'TRUE'}}]}),step('GENERIC',{content:'Tool is running in the background with task id: daemon'}),step('PLANNER_RESPONSE',{content:'Listo'})]);
scenario('cancel',[step('GENERIC',{content:'Tool is running as a background task with task id: bg1'}),step('GENERIC',{content:'Task "bg1" completed'}),step('PLANNER_RESPONSE',{content:'Terminó'})]);
scenario('status-and-sender',[step('GENERIC',{content:'Task: bg2 Status: RUNNING'}),step('SYSTEM_MESSAGE',{content:'(sender=bg2) Hecho'}),step('ERROR_MESSAGE',{error:'Error: Stream interrumpido'})]);
scenario('kill',[step('GENERIC',{content:'Task: bg2 Status: RUNNING'}),step('PLANNER_RESPONSE',{tool_calls:[{name:'manage_task',args:{Action:'"kill"',TaskId:'"bg2"'}}]})]);
scenario('zero-tasks',[step('GENERIC',{content:'Task: bg2 Status: RUNNING'}),step('GENERIC',{content:'You have 0 background task(s) currently running'}),step('ERROR_MESSAGE')]);
const row={conversation_id:id,title:' Título DB ',preview:'Vista previa',step_count:30,last_modified_time:new Date(now).toISOString(),workspace_uris:JSON.stringify(['file:///E:/Mi%20Proyecto']),status:'CASCADE_RUN_STATUS_RUNNING',source:'cli',agent_name:'',parent_conversation_id:null,nesting_depth:0,not_fully_idle:1,killed:0,last_user_input_time:null};
scenario('database',[step('PLANNER_RESPONSE',{content:'Trabajando',input_tokens:1000,cache_read_tokens:3000,output_tokens:50})],{'log/cli-demo.log':`Print mode: starting\nCreated conversation ${id}\n`},[row,{...row,conversation_id:'child',parent_conversation_id:id,title:'Auxiliar'}]);
scenario('subagent',[],{},[{...row,parent_conversation_id:'parent',not_fully_idle:0,status:'CASCADE_RUN_STATUS_IDLE'}]);
scenario('weekly-boundaries',[step('PLANNER_RESPONSE',{input_tokens:100},7*86400000),step('PLANNER_RESPONSE',{input_tokens:200},5*3600000),step('PLANNER_RESPONSE',{input_tokens:300},3600000),step('PLANNER_RESPONSE',{input_tokens:400},-900000)]);
scenario('exhausted-5h',[step('PLANNER_RESPONSE',{input_tokens:1000})],{},[],{...unknown,state:'exhausted',exhausted:true,window:'5h',resetAt:now+3600000});
scenario('reset-5h',[step('PLANNER_RESPONSE',{input_tokens:1000},7200000),step('PLANNER_RESPONSE',{input_tokens:20})],{},[],{...unknown,state:'recovered',window:'5h',resetAt:now-3600000,lastResetAt:now-3600000});
scenario('exhausted-week',[step('PLANNER_RESPONSE',{input_tokens:100})],{},[],{...unknown,state:'exhausted',exhausted:true,window:'7d',resetAt:now+86400000});
scenario('official',[step('PLANNER_RESPONSE',{input_tokens:1000000})],{},[],{...unknown,officialApi:{available:true,fetchedAt:now-1000,projectId:'official',region:'global',userTier:'standard',weekly:{usedPctRounded:1},fiveHour:{usedPctRounded:65,resetAt:now+3600000},stale:false}},{agyFiveHourLimitM:0,agySevenDayLimitM:200,agyPoolLimitM:400});
fs.rmSync(root,{recursive:true,force:true});process.stdout.write(JSON.stringify(cases,null,2));
