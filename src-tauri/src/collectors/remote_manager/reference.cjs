const fs=require('fs'),path=require('path'),vm=require('vm');
const root=path.resolve(__dirname,'../../../..');let time=1800000000000;
const ctx={require,module:{exports:{}},console,Date:{now:()=>time}};
vm.runInNewContext(fs.readFileSync(path.join(root,'src/collectors/remoteManager.js'),'utf8'),ctx);
const m=new ctx.module.exports.RemoteManager({config:{}});
const payloads=[null,{}, {host:'  srv\u0000\nX ',provider:'AGY',sessionId:'a',cwd:'/tmp/project/',state:'working',tokens:{input:12,cacheRead:25,cacheWrite:6,output:3}},
 {host:'srv  X',provider:'agy',sessionId:'a',event:'Stop',tokens:{input:0},message:' hola\n mundo '},
 {host:'srv  X',provider:'agy',sessionId:'a',notificationType:'permission_prompt',updatedAt:1900000000000},
 {host:'srv  X',provider:'agy',sessionId:'a',state:'closed',turns:4},
 ...['idle','permission','working','running','closed','invalid'].map((state,i)=>({host:'other',id:String(i),state,provider:'codex',tokens:{input:-2,cacheRead:'15',output:1e15}})),
 ...['Stop','SubagentStop','Notification','PreToolUse','PostToolUse','PreInvocation'].map((event,i)=>({host:'events',sessionId:String(i),event,state:'permission'})),
 {host:'x'.repeat(80),sessionId:'s'.repeat(140),title:'t'.repeat(150),cwd:'c'.repeat(280),message:'m'.repeat(280),currentAction:'a'.repeat(130),tokens:{input:'bad',cacheRead:3},totalTokens:99,updatedAt:-12},
 {host:'white',provider:' ',sessionId:' ',turns:'nonnumeric',tokens:{total:0}},
 {host:'servidor-á',title:'Sesión de código 🎁',message:'sí, continuá',tokens:{input:true}},
 {host:{obj:1},title:['a',null,'b'],tokens:{input:'0x10'}},
];
const steps=payloads.map(payload=>{
 const step={payload,transport:'http',time,expected:m.ingestRemotePayload(payload,'http')};time++;return step;
});
fs.writeFileSync(path.join(__dirname,'reference.json'),JSON.stringify(steps,null,2));
