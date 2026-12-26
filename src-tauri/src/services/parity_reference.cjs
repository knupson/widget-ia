// Regenerar desde la raíz: node src-tauri/src/services/parity_reference.cjs
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const root = path.resolve(__dirname, '../../..');
const project = require(path.join(root, 'src/services/projectUsage'));
const history = require(path.join(root, 'src/services/usageHistory'));
const now = Date.parse('2026-10-30T18:00:00Z');
const lines = [
  {type:'assistant',cwd:'E:/repos/paridad',timestamp:'2026-10-29T12:00:00Z',message:{id:'m1',model:'z-nuevo',usage:{input_tokens:100,output_tokens:2}}},
  {type:'assistant',cwd:'E:/repos/paridad',timestamp:'2026-10-28T12:00:00Z',message:{id:'m2',model:'a-nuevo',usage:{input_tokens:100,output_tokens:2}}},
  {type:'assistant',cwd:'E:/repos/paridad',timestamp:'2026-10-29T13:00:00Z',message:{id:'m3',model:'claude-opus-5-5',usage:{input_tokens:10,output_tokens:2}}},
  {type:'assistant',cwd:'E:/repos/paridad',timestamp:'2026-10-29',message:{id:'m4',model:'claude-sonnet-5-5',usage:{input_tokens:10,output_tokens:2}}},
  {type:'assistant',cwd:'E:/repos/paridad',timestamp:'2026-10-29T13:00:00',message:{id:'m5',model:'claude-haiku-5-5',usage:{input_tokens:10,output_tokens:2}}},
  {type:'assistant',cwd:'E:/repos/paridad',timestamp:'2026-10-29T14:00:00Z',message:{id:'m6',model:'claude-fable-5-1',usage:{input_tokens:3.5,output_tokens:2.25}}},
];
const transcripts = [lines, [...lines].reverse()].map(v=>v.map(x=>JSON.stringify(x)).join('\n'));
const projects = transcripts.map(content => {
  const record = project.parseClaudeTranscriptContent(content);
  return {content,record,report:project.aggregateUsageRecords([record],{now}),repriced:project.repriceUsageReport(project.aggregateUsageRecords([record],{now}))};
});
const names = ['Zeta','zeta','Álfa','alfa','Beta','beta','_x','-x'];
const namedRecords = names.map(name=>({...projects[0].record,cwd:'E:/'+name}));
const orderedProjects = project.aggregateUsageRecords(namedRecords,{now}).projects.map(p=>p.name);
const absentSource = 'fixture-paridad-fuente-ausente';
const failedScanner = project.createIncrementalScanner({claudeProjectsDir:absentSource,codexSessionsDir:null,cacheFilePath:null});
const absentError = failedScanner.scan({now}).report.coverage.errors[0];
absentError.message = absentError.message.replace(path.resolve(absentSource),'<fuente>');
const quotaCases = [true,false,'123.5',[456],null,0,-10].map(reset=>({available:true,fiveHourPct:80,nextFiveHourResetAt:reset}));
const histories = quotaCases.map(quota=>({quota,values:history.extractOfficialQuotaValues({claudeQuota:quota})}));
const rangeNow = 86400000;
const samples = [-0.5,0,rangeNow+60000,rangeNow+60000.5].map(t=>({t,v:[{k:'claude_5h',p:23}]}));
const ranges = ['1h','24h','7d','bad'].map(range=>({range,samples,now:rangeNow,result:history.queryRange(samples,range,rangeNow)}));

// El lector original opera contra un filesystem en memoria y un reloj fijo.
const files = new Map();
const home = path.join(root,'fixture-home');
const agy = path.join(home,'.gemini/antigravity-cli/brain/test/.system_generated/logs/transcript.jsonl');
const cliDir = path.join(home,'.claude/projects/proyecto');
const cli = path.join(cliDir,'test.jsonl');
const agySteps = ['1969-12-31T23:59:59Z','2026-10-29','2026-10-29T13:00:00'].map((created_at,i)=>({type:'USER_INPUT',content:'Mensaje '+i,created_at,step_index:i}));
const cliSteps = agySteps.map((s,i)=>({type:'user',uuid:'u'+i,timestamp:s.created_at,message:{content:s.content}}));
files.set(agy,agySteps.map(x=>JSON.stringify(x)).join('\n'));
files.set(cli,cliSteps.map(x=>JSON.stringify(x)).join('\n'));
const mockFs = {existsSync:p=>files.has(p)||p.endsWith('projects'),readFileSync:p=>{if(!files.has(p))throw Error('ENOENT');return files.get(p)},statSync:p=>({mtimeMs:1,size:files.get(p)?.length||0,ino:1,birthtimeMs:1}),readdirSync:p=>p.endsWith('projects')?['proyecto']:[]};
class Clock extends Date { static now(){return now;} }
const sandbox = {require:id=>id==='fs'?mockFs:id==='os'?{homedir:()=>home}:id==='./leveldbWal'?{unpackLevelDbWal:()=>[]}:require(id),module:{exports:{}},process:{env:{APPDATA:home}},Date:Clock,Buffer};
vm.runInNewContext(fs.readFileSync(path.join(root,'src/services/conversationReader.js'),'utf8')+'\nmodule.exports.readAgyConversation=readAgyConversation;module.exports.readClaudeCliConversation=readClaudeCliConversation;module.exports.summarizeToolCall=summarizeToolCall;',sandbox);
const conversations = {agy:files.get(agy),cli:files.get(cli),agyMessages:sandbox.module.exports.readAgyConversation('test',0),cliMessages:sandbox.module.exports.readClaudeCliConversation('test',0)};
conversations.fallbacks = [{id:'claude:missing',title:123},{id:'claude-app:missing',surface:'app'}].map(meta=>({meta,result:sandbox.module.exports.getSessionMessages(meta.id,[meta])}));
conversations.tools = [{name:123,input:{Path:'C:\\'}},{name:'read',input:{Path:'C:archivo.txt'}}].map(tool=>({tool,result:sandbox.module.exports.summarizeToolCall(tool)}));
fs.writeFileSync(path.join(__dirname,'parity_reference.json'),JSON.stringify({now,projects,histories,ranges,conversations,names,orderedProjects,absentError},null,2)+'\n','utf8');
