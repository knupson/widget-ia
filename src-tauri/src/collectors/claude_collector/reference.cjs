// Genera fixtures con el JS original; sólo usa archivos temporales propios.
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const vm = require('node:vm');
const v8 = require('node:v8');
const { createRequire } = require('node:module');
const source = path.resolve(__dirname, '../../../../src/collectors/claudeCollector.js');
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'aipulse-claude-fixtures-'));
const now = Date.parse('2026-12-25T15:00:00Z');
const DAY = 24*60*60*1000;
class Clock extends Date { static now() { return now; } }
function literal(bytes) {
  const header = []; let n = bytes.length;
  do { header.push((n & 127) | (n > 127 ? 128 : 0)); n >>>= 7; } while (n);
  const len = bytes.length - 1;
  const tag = len < 60 ? [len << 2] : len < 256 ? [240, len] : [244, len & 255, len >>> 8];
  return Buffer.concat([Buffer.from(header), Buffer.from(tag), bytes]);
}
function walRecord(bytes) {
  const out = Buffer.alloc(7 + bytes.length); out.writeUInt16LE(bytes.length, 4); out[6] = 1; bytes.copy(out, 7); return out;
}
const id = '12345678-1234-1234-1234-123456789abc';
const other = 'abcdefab-1234-1234-1234-123456789abc';
const queries = {clientState:{queries:[
  {queryKey:['project_list'],state:{data:{pages:[{data:[{uuid:'proj',name:'Mi proyecto'}]}]}}},
  {queryKey:['chat_conversation_list'],state:{data:[{uuid:id,name:'Conversación á 😀',model:'opus',project_uuid:'proj',updated_at:new Date(now-1000).toISOString()}, {uuid:other,name:'Historial',created_at:new Date(now-3600000).toISOString()}]}}
]}};
const blob = Buffer.concat([Buffer.from([0xff,0x11,0x01]), literal(v8.serialize(queries))]);
const message = {conversationUuid:id, writtenAt:now-1000, messageCount:4, approxBytes:14000, tree:{model:'opus',chat_messages:[
  {sender:'human',text:'Hola mundo',updated_at:new Date(now-2000).toISOString()},
  {sender:'assistant',content:[{type:'text',text:'Respuesta 😀'}],updated_at:new Date(now-1000).toISOString()}
]}};
const fixtures = [];
function scenario(name, fileValues, options = {}) {
  const dir = path.join(root,name); const home = path.join(dir,'home'); const app = path.join(dir,'Claude');
  fs.mkdirSync(home,{recursive:true}); fs.mkdirSync(app,{recursive:true});
  const files = [];
  for (const [relative,value] of Object.entries(fileValues)) {
    const bytes = Buffer.isBuffer(value) ? value : Buffer.from(typeof value === 'string' ? value : JSON.stringify(value));
    const filePath = relative.startsWith('app/') ? 'Claude/'+relative.slice(4) : relative;
    const dest = path.join(dir,filePath); fs.mkdirSync(path.dirname(dest),{recursive:true}); fs.writeFileSync(dest,bytes); fs.utimesSync(dest,new Date(now),new Date(now));
    files.push({path:filePath,base64:bytes.toString('base64')});
  }
  const requireOriginal = createRequire(source);
  const fsFinal = new Proxy(fs,{get(target,key){if(key==='openSync' && options.open) return (p,...args)=>{if(p===path.join(app,'lockfile')){const e=new Error('fixture');e.code='EBUSY';throw e;}return fs.openSync(p,...args);};return target[key];}});
  const mod={exports:{}};
  vm.runInNewContext(fs.readFileSync(source,'utf8'),{require(name){if(name==='os')return {...os,homedir:()=>home};if(name==='fs')return fsFinal;return requireOriginal(name);},module:mod,exports:mod.exports,Buffer,Date:Clock,process:{env:{APPDATA:dir},kill(pid){if(pid!==424242){const e=new Error('fixture');e.code='ESRCH';throw e;}}}},{filename:source});
  const expected = mod.exports.collectClaudeData(new Map(Object.entries(options.hooks || {})));
  fixtures.push({name,now,open:!!options.open,hooks:options.hooks||{},files,expected});
}
try {
  scenario('empty',{});
  scenario('desktop-live',{
    'app/lockfile':'',
    'app/Local Storage/leveldb/000001.log':Buffer.from(`"key":"chat:${id}","title":"Drawer"\0"snapshots":{"${id}":{"selectedItem":null,"at":${now-500}}}\0`,'utf16le'),
    'app/IndexedDB/https_claude.ai_0.indexeddb.blob/1/00/1':blob,
    'app/IndexedDB/https_claude.ai_0.indexeddb.leveldb/000001.log':walRecord(v8.serialize(message))
  },{open:true});
  scenario('desktop-closed',{'app/IndexedDB/https_claude.ai_0.indexeddb.blob/1/00/1':blob,'app/Session Storage/000001.log':'x'});
  const events = `"conversation_uuid":"${id}","eventTimestamp":"${new Date(now-1000).toISOString()}","event":"claudeai.message.first_text"`;
  scenario('desktop-telemetry',{'app/lockfile':'','app/Local Storage/leveldb/000001.ldb':events},{open:true});
  scenario('desktop-finished',{'app/lockfile':'','app/Session Storage/000001.log':'x','app/IndexedDB/https_claude.ai_0.indexeddb.leveldb/000001.log':walRecord(v8.serialize({...message,tree:{chat_messages:[{sender:'assistant',text:'Listo',stop_reason:'end_turn',updated_at:new Date(now-1000).toISOString()}]}}))},{open:true});
  scenario('quota-reset',{
    'home/.claude.json':{cachedUsageUtilization:{utilization:{seven_day:{resets_at:now-DAY},five_hour:{resets_at:now-1000},seven_day_opus:{utilization:0,resets_at:now+DAY},seven_day_sonnet:{utilization:20,resets_at:now-1},omelette_promotional:true}}},
    'app/plan-usage-history.json':[{t:now-7*DAY,u:{fh:0,sd:80}},{t:now-6*DAY,u:{fh:10,sd:2}},{t:now-10000,u:{fh:30,sd:70}},{t:now,u:{fh:2,sd:3}}]
  });
  scenario('quota-stale',{'app/plan-usage-history.json':{account:[{t:now-46*60000,u:{fh:100,sd:99}}]}});
  scenario('quota-cli',{'home/.claude/ai-pulse/claude-rate-limits.json':{lastSeenAt:now,updatedAt:now-1000,fiveHour:{pct:44,resetsAt:now-1},sevenDay:{pct:70,resetsAt:now+DAY}}});
  scenario('quota-desktop-wins',{'app/plan-usage-history.json':[{t:now,u:{fh:12,sd:34}}],'home/.claude/ai-pulse/claude-rate-limits.json':{lastSeenAt:now-1,fiveHour:{pct:99,resetsAt:now+DAY}}});
  const lines = [
    {type:'user',timestamp:now-5000,cwd:'E:\\demo',message:{content:'hola   mundo'}},
    {type:'assistant',timestamp:now-4000,requestId:'r',gitBranch:'proto',message:{model:'opus[1m]',usage:{input_tokens:100,cache_read_input_tokens:15,cache_creation_input_tokens:20,output_tokens:7},content:[{type:'text',text:'Respuesta'},{type:'tool_use',name:'Bash',input:{command:'cargo test',run_in_background:true}}],stop_reason:'tool_use'}},
    {type:'assistant',timestamp:now-3000,requestId:'r',message:{model:'opus[1m]',usage:{input_tokens:100,output_tokens:7},content:[]}},
    {type:'user',timestamp:now-2000,message:{content:[{type:'tool_result'}]},toolUseResult:{isAsync:true}}
  ].map(v=>JSON.stringify(v)).join('\n')+'\n';
  scenario('cli-session',{'home/.claude/projects/demo/session.jsonl':lines,'home/.claude/sessions/session.json':{sessionId:'session',pid:424242,entrypoint:'sdk-cli',status:'idle',updatedAt:now}}, {hooks:{session:{state:'waiting_approval',timestamp:now,message:'Confirmá'}}});
  scenario('invalid-inputs',{'home/.claude.json':'{','app/plan-usage-history.json':'{','home/.claude/ai-pulse/claude-rate-limits.json':'{','home/.claude/projects/demo/broken.jsonl':'{\n','home/.claude/sessions/bad.json':'{'});
  scenario('quota-empty-history',{'app/plan-usage-history.json':[]});
  scenario('quota-no-percentages',{'app/plan-usage-history.json':[{t:now,u:{fh:'12',sd:null}}]});
  scenario('quota-stale-cli',{'home/.claude/ai-pulse/claude-rate-limits.json':{lastSeenAt:now-45*60000-1,fiveHour:{pct:99,resetsAt:now+DAY}}});
  scenario('quota-fresh-boundary',{'app/plan-usage-history.json':[{t:now-45*60000,u:{fh:23,sd:42}}]});
  scenario('quota-bonus',{'app/plan-usage-history.json':[{t:now-DAY,u:{fh:4,sd:90}},{t:now-DAY+1000,u:{fh:0,sd:2}},{t:now-1000,u:{fh:10,sd:60}},{t:now,u:{fh:15,sd:3}}]});
  const common = {type:'assistant',timestamp:now,requestId:'r',message:{model:'opus',usage:{input_tokens:100,cache_read_input_tokens:5,output_tokens:7},content:[{type:'text',text:'Uno'}]}};
  const steps = [
    {op:'write',text:JSON.stringify(common).slice(0,30)},
    {op:'append',text:JSON.stringify(common).slice(30)+'\n'},
    {op:'append',text:JSON.stringify(common)+'\n{\n'},
    {op:'append',text:JSON.stringify({type:'assistant',timestamp:now,requestId:'s',message:{usage:{input_tokens:200001},content:[],stop_reason:'end_turn'}})+'\n'},
    {op:'append',text:JSON.stringify({type:'assistant',message:{usage:{input_tokens:-1},content:[]}})+'\n'},
    {op:'write',text:JSON.stringify({type:'user',timestamp:now,message:{content:'Reemplazado ' + 'x'.repeat(600)}})+'\n'},
    {op:'append',text:JSON.stringify({type:'assistant',message:{model:'opus[1m]',usage:{input_tokens:1,cache_creation_input_tokens:null},content:[{type:'tool_use',name:'Agent',input:{description:'Revisá'}}],stop_reason:'tool_use'}})+'\n'},
    {op:'append',text:JSON.stringify({type:'user',message:{content:[{type:'tool_result',background_task_id:'bg'}]}})+'\n'},
    {op:'append',text:JSON.stringify({type:'assistant',message:{content:[{type:'tool_use',name:'TaskStop',input:{}}],stop_reason:'tool_use'}})+'\n'},
    {op:'append',text:JSON.stringify({type:'user',message:{content:'<command-name>/usage'}})+'\n'},
    {op:'append',text:JSON.stringify({type:'user',message:{content:'[Request interrupted by user]'}})+'\n'},
    {op:'append',text:JSON.stringify({type:'assistant',message:{usage:{input_tokens:'42'},content:[{type:'tool_use',name:'Bash'}]}})+'\n'},
  ];
  const parsePath=path.join(root,'incremental.jsonl');
  const parseModule={exports:{}};
  vm.runInNewContext(fs.readFileSync(source,'utf8'),{require:createRequire(source),module:parseModule,Buffer,Date:Clock,process},{filename:source});
  for (let i=0;i<steps.length;i++) {
    const step=steps[i];if(step.op==='write')fs.writeFileSync(parsePath,step.text);else fs.appendFileSync(parsePath,step.text);
    fs.utimesSync(parsePath,new Date(now+i),new Date(now+i));step.expected=structuredClone(parseModule.exports.parseClaudeJsonl(parsePath));
  }
  fs.writeFileSync(path.join(__dirname,'incremental.json'),JSON.stringify({now,steps},null,2)+'\n');
  fs.writeFileSync(path.join(__dirname,'reference.json'),JSON.stringify(fixtures,null,2)+'\n');
  console.log(`Fixtures generados: ${fixtures.length}`);
} finally {fs.rmSync(root,{recursive:true,force:true});}
