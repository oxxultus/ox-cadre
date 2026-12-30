// oxlint-disable effecttsgo/node-builtin-import -- Wire test against a compiled server and a real SQLite fixture.
import * as NodeChildProcess from "node:child_process";
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";
import * as NodeSqlite from "node:sqlite";
import {
  ORCHESTRATION_PROTOCOL_VERSION_TEXT,
  AuthStandardClientScopes,
  AuthAccessTokenType,
  CommandId,
  MessageId,
  IssueTrackerKind,
  SourceControlProviderKind,
  ProviderDriverKind,
  ProviderInstanceId,
  UsageDay,
  ProjectId,
  ScheduledTaskId,
  OrchestrationV2AppThreadJson,
  OrchestrationV2TurnItemJson,
  ThreadId,
  ComposerContextId,
} from "@t3tools/contracts";
import { mcpAppFromToolItem } from "@t3tools/shared/toolOutput";
import { fileContentRevision } from "@t3tools/shared/fileContentRevision";
import * as HostProcess from "@t3tools/shared/HostProcess";
import { DEFAULT_RESOLVED_KEYBINDINGS } from "@t3tools/shared/keybindings";
import { DpopPublicJwk } from "@t3tools/shared/dpopCommon";
import * as Digest from "effect/crypto/Digest";
import * as SecureRandom from "effect/crypto/SecureRandom";
import { createProof, type DpopProofKey } from "../relay/dpopProof.ts";
import * as Clock from "effect/Clock";
import * as HttpBody from "effect/http/HttpBody";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Redacted from "effect/Redacted";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { RpcClient, RpcSerialization } from "effect/rpc";
import * as Socket from "effect/socket/Socket";
import { expect, it } from "@effect/vitest";
import * as HttpClient from "effect/http/HttpClient";
import {
  bootstrapRemoteBearerSession,
  exchangeRemoteDpopAccessToken,
  resolveRemoteDpopWebSocketConnectionUrl,
  fetchRemoteSessionState,
  resolveRemoteWebSocketConnectionUrl,
} from "../authorization/remote.ts";
import {
  deriveThreadQueueWorkflowState,
  threadCanSteer,
  threadSteersWithImages,
} from "../state/threadWorkflows.ts";
import { appendOrchestrationProtocol } from "../connection/compatibility.ts";
import { fetchRemoteEnvironmentDescriptor } from "../environment/descriptor.ts";
import {
  v2MessageRow,
  v2Projection,
  v2Project,
  v2ThreadId,
} from "../state/orchestrationV2TestFixtures.ts";
import { layerRemoteHttpClient, makeEnvironmentHttpApiGroupClient } from "./http.ts";
import { makeWsRpcProtocolClient, type WsRpcProtocolClient } from "./protocol.ts";

const supportsPty = HostProcess.Platform.defaultValue() !== "win32";
const binary = HostProcess.Environment.defaultValue().CADRE_RUST_SERVER_BIN;

const encodeItem = Schema.encodeSync(OrchestrationV2TurnItemJson);
const encodeThread = Schema.encodeSync(OrchestrationV2AppThreadJson);
const decodeLaunch = Schema.decodeUnknownSync(
  Schema.fromJsonString(Schema.Struct({ origin: Schema.String, environmentId: Schema.String })),
);

function seedSnapshot(file: string) {
  using db = new NodeSqlite.DatabaseSync(file);
  const schema = new URL("../../../../cadre-server/src/schema.sql", import.meta.url);
  db.exec(NodeFS.readFileSync(schema, "utf8"));
  db.exec(`
    CREATE TABLE workflow_runs (run_id TEXT PRIMARY KEY,workflow TEXT,version INTEGER,title TEXT,status TEXT,detail TEXT,result_json TEXT,pauses INTEGER,started_at TEXT,updated_at TEXT,ended_at TEXT,parent_run_id TEXT,parent_wait TEXT,tags_json TEXT,subject_json TEXT,subject_url TEXT,subject_key TEXT,subject_kind TEXT,input_json TEXT);
    CREATE TABLE workflow_steps(run_id TEXT,name TEXT,kind TEXT,status TEXT,attempts INTEGER,detail TEXT,thread_id TEXT,environment_id TEXT,result_json TEXT,said TEXT,started_at TEXT,ended_at TEXT);
    CREATE TABLE workflow_waits(run_id TEXT,name TEXT,request_json TEXT,opened_at TEXT,signalled_at TEXT,token TEXT);
    CREATE TABLE workflow_run_references(run_id TEXT,kind TEXT,key TEXT,address_json TEXT,title TEXT,url TEXT,state TEXT,steps_json TEXT,origin TEXT);
    INSERT INTO workflow_runs VALUES
      ('parent','triage',2,'Review','waiting',NULL,NULL,0,'2026-01-01','2026-01-02',NULL,NULL,NULL,'["urgent"]',NULL,NULL,NULL,NULL,'private-input'),
      ('child','checks',1,'Checks','completed',NULL,json_quote(printf('%.*c',2500,'a')),0,'2026-01-02','2026-01-02','2026-01-02','parent','test','[]',NULL,NULL,NULL,NULL,NULL);
    INSERT INTO workflow_steps VALUES ('parent','inspect','agent','completed',1,NULL,'thread-v2',NULL,'true','ok','2026-01-01','2026-01-02');
    INSERT INTO workflow_waits VALUES ('parent','approve','{"kind":"review"}','2026-01-02',NULL,'private-token');
    INSERT INTO workflow_run_references VALUES ('parent','issue','issue-key','{}','Bug','https://example.invalid/issue','open','["inspect"]','step');
    CREATE TABLE home_widgets (widget_id TEXT PRIMARY KEY,title TEXT NOT NULL,elements_json TEXT NOT NULL,thread_id TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL);
    INSERT INTO home_widgets VALUES ('steps','Steps','[{"type":"list","toggleable":true,"items":[{"text":"read"}]},{"type":"counter","label":"pages","value":0}]',NULL,'2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z');
    INSERT INTO orchestration_events
      (sequence,aggregate_kind,application_event_version,event_id,stream_id,stream_version,event_type,occurred_at,actor_kind,payload_json,metadata_json)
    VALUES
      (4,'project',1,'p','project',0,'project.created','2026-01-01T00:00:00.000Z','server','{}','{}'),
      (9,'thread',2,'t','thread-v2',0,'thread.created','2026-01-01T00:00:00.000Z','server','{}','{}'),
      (11,'thread',1,'old','legacy',0,'thread.created','2026-01-01T00:00:00.000Z','server','{}','{}');
    UPDATE orchestration_v2_projection_metadata SET last_sequence=9;
    INSERT INTO orchestration_v2_projection_messages (thread_id,message_id,role,streaming,created_at,updated_at,payload_json) VALUES
      ('thread-v2','m1','user',0,'2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z','{"text":"private prompt","createdBy":"user"}'),
      ('thread-v2','m2','user',0,'2026-01-01T00:00:00.000Z','2026-01-01T00:01:00.000Z','{"text":" /compact ","createdBy":"agent","creationSource":"server"}');
    INSERT INTO orchestration_v2_projection_runs (thread_id,run_id,ordinal,provider,status,requested_at,completed_at,payload_json) VALUES
      ('thread-v2','r1',1,'codex','completed','2026-01-01T00:00:00.000Z','2026-01-01T00:00:10.000Z',
       '{"startedAt":"2026-01-01T00:00:01.000Z","userMessageId":"m1"}'),
      ('thread-v2','r2',2,'codex','completed','2026-01-01T00:01:00.000Z','2026-01-01T00:01:02.000Z',
       '{"startedAt":"2026-01-01T00:01:01.000Z","userMessageId":"m2"}');
    INSERT INTO orchestration_v2_projection_runs (thread_id,run_id,ordinal,provider,status,requested_at,completed_at,payload_json) VALUES
      ('other','r3',1,'codex','running','2026-01-01T00:02:00.000Z',NULL,'{"workStartedAt":"2026-01-01T00:02:01.000Z"}');
    INSERT INTO orchestration_v2_projection_runtime_requests (runtime_request_id,thread_id,node_id,status,kind,created_at,payload_json) VALUES
      ('q1','other','node','pending','user_input','2026-01-01T00:02:02.000Z',
       '{"responseCapability":{"type":"message"},"text":"private question"}');
    INSERT INTO orchestration_v2_projection_runs (thread_id,run_id,ordinal,provider,status,requested_at,completed_at,payload_json) VALUES
      ('thread-v2','r4',3,'codex','queued','2026-01-01T00:03:00.000Z',NULL,'{"queueHeld":true}');
    INSERT INTO orchestration_v2_projection_turn_items (turn_item_id,ordinal,updated_at,thread_id,run_id,type,status,payload_json) VALUES
      ('queued',1,'2026-01-01T00:03:00.000Z','thread-v2','r4','user_message','pending','{"inputIntent":"queued_turn"}');
    INSERT INTO orchestration_v2_projection_turn_item_counts VALUES ('thread-v2','r4',1);
    INSERT INTO orchestration_v2_projection_thread_item_counts VALUES ('thread-v2', 5);
    INSERT INTO orchestration_v2_projection_plans (thread_id,kind,status,plan_id,node_id,payload_json) VALUES ('thread-v2','proposed_plan','active','plan','node','{}');
  `);
  db.prepare(
    "INSERT INTO projection_projects (project_id,title,workspace_root,created_at,updated_at,scripts_json,tracked_folders_json) VALUES (?,?,?,?,?,'[]',?)",
  ).run(
    v2Project.id,
    v2Project.title,
    v2Project.workspaceRoot,
    v2Project.createdAt,
    v2Project.updatedAt,
    JSON.stringify([{ path: "/extra", name: "Extra" }]),
  );
  const insert = db.prepare(
    "INSERT INTO orchestration_v2_projection_threads (thread_id,title,project_id,deleted_at,archived_at,created_at,payload_json,updated_at,default_provider,runtime_mode,interaction_mode) VALUES (?,?,?,?,?,?,?,?,'codex','full-access','default')",
  );
  const thread = encodeThread(v2Projection.thread);
  const item = encodeItem({
    ...v2MessageRow("저장된 대화", 1).item,
    threadId: ThreadId.make("archive"),
  });
  db.prepare(
    "INSERT INTO orchestration_v2_projection_turn_items (thread_id,type,status,payload_json,turn_item_id,ordinal,updated_at) VALUES ('archive','user_message','completed',?,?,1,?)",
  ).run(JSON.stringify(item), item.id, thread.updatedAt);
  db.prepare(
    "INSERT INTO orchestration_v2_projection_messages (thread_id,message_id,role,updated_at,payload_json,created_at,streaming) VALUES ('archive',?,'user',?,?,?,0)",
  ).run(
    item.id,
    thread.updatedAt,
    JSON.stringify({
      id: item.id,
      threadId: "archive",
      runId: null,
      nodeId: null,
      role: "user",
      text: "저장된 대화",
      createdBy: "user",
      creationSource: "web",
      attachments: [],
      streaming: false,
      createdAt: thread.createdAt,
      updatedAt: thread.updatedAt,
    }),
    thread.createdAt,
  );
  for (const [id, worktreePath] of [
    [v2ThreadId, "/work/a"],
    ["archive", "/work/a/pkg"],
    ["deleted", "/work/a"],
    ["other", "/work/abc"],
  ] as const) {
    const archivedAt = id === "archive" ? thread.updatedAt : null;
    const deletedAt = id === "deleted" ? thread.updatedAt : null;
    insert.run(
      id,
      thread.title,
      thread.projectId,
      deletedAt,
      archivedAt,
      thread.createdAt,
      JSON.stringify({
        ...thread,
        id,
        worktreePath,
        archivedAt,
        deletedAt,
        lineage: { ...thread.lineage, rootThreadId: id },
      }),
      thread.updatedAt,
    );
  }
}

const pixelPng = {
  type: "image",
  name: "pixel.png",
  mimeType: "image/png",
  sizeBytes: 68,
  dataUrl:
    "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
} as const;

const codexAgent = `
const fs = require("node:fs");
const profile = process.env.CODEX_HOME + "/signed-in";
if(process.env.CODEX_HOME !== process.env.HOME || process.env.OPENAI_API_KEY)process.exit(1);
const reply = v => console.log(JSON.stringify(v));
const threadId="native-thread",turnId="native-turn";
let proposed=false;
const notify=(method,params)=>reply({method,params:{threadId,turnId,...params}});
require("node:readline").createInterface({input:process.stdin}).on("line",line=>{
  const {id,method,params,result}=JSON.parse(line);
  const ok=result=>reply({id,result});
  if(method==="initialize")ok({});
  else if(method==="initialized")return;
  else if(method==="account/read")ok({requiresOpenaiAuth:true,account:fs.existsSync(profile)?{type:"chatgpt"}:null});
  else if(method==="account/rateLimits/read")ok({
    rateLimits:{primary:{usedPercent:46,resetsAt:1800000000},secondary:{usedPercent:72},individualLimit:{remainingPercent:66}},
    rateLimitResetCredits:{availableCount:1,credits:[{status:"available",expiresAt:1800000000}]}
  });
  else if(method==="account/rateLimitResetCredit/consume"){
    const receipt=profile+".request";
    if(params.creditId!=="credit-test" || !params.idempotencyKey)process.exit(9);
    if(!fs.existsSync(receipt)){
      fs.writeFileSync(receipt,params.idempotencyKey);
      process.exit(8);
    }
    if(fs.readFileSync(receipt,"utf8")!==params.idempotencyKey)process.exit(7);
    ok({outcome:"alreadyRedeemed"});
  }
  else if(method==="feedback/upload"){
    if(params.threadId!==threadId||params.includeLogs!==true||params.reason!=="fixture"||params.classification!=="bug")process.exit(6);
    ok({threadId:"feedback-fixture"})
  }
  else if(method==="account/login/start"){
    if(params.type==="chatgptDeviceCode")return ok({type:params.type,loginId:"fixture",verificationUrl:"https://example.invalid/device",userCode:"TEST-ONLY"});
    ok({type:"chatgpt",loginId:"fixture",authUrl:"https://example.invalid/login"});
    fs.writeFileSync(profile,"fixture");
    notify("account/login/completed",{loginId:"fixture",success:true});
  }else if(method==="account/logout"){fs.unlinkSync(profile);ok({})}
  else if(method==="mcpServer/resource/read"&&params.threadId===threadId&&params.server==="docs")ok({contents:[{uri:params.uri,mimeType:"text/html;profile=mcp-app",text:"<p>document</p>",_meta:{ui:{csp:{connectDomains:["https://docs.test","*","https://example.test; default-src *"]}}}}]});
  else if(method==="mcpServerStatus/list"&&params.threadId===threadId&&params.serverName==="docs")ok({data:[{name:"docs",tools:{view:{name:"view",annotations:{readOnlyHint:true,title:"View"},_meta:{ui:{visibility:["app"]}}},hidden:{name:"hidden",_meta:{ui:{visibility:["model"]}}}}}]});
  else if(method==="mcpServer/tool/call"&&params.threadId===threadId&&params.server==="docs")ok({content:[{type:"text",text:params.tool}]});
  else if(method==="model/list")ok({data:[{model:"fixture",displayName:"Fixture",isDefault:true,inputModalities:["text","image"],defaultReasoningEffort:"low",
    supportedReasoningEfforts:[{reasoningEffort:"low"},{reasoningEffort:"high"}]}],nextCursor:null});
  else if(method==="skills/list")ok({data:[{cwd:params.cwds[0],skills:["off","project","thread"].map(name=>({name,path:params.cwds[0]+"/"+name+"/SKILL.md",enabled:true}))}]});
  else if(method==="configRequirements/read")ok({requirements:null});
  else if((method==="thread/resume"||method==="thread/start")&&params.sandbox==="danger-full-access"&&params.approvalPolicy?.granular?.sandbox_approval===false){
    ok({thread:{id:threadId},model:params.model,cwd:params.cwd,sandbox:{type:"dangerFullAccess"},approvalPolicy:params.approvalPolicy,approvalsReviewer:"user"});
  }else if(method==="turn/start"&&params.sandboxPolicy.type==="dangerFullAccess"&&params.approvalPolicy?.granular?.sandbox_approval===false){
    ok({turn:{id:turnId}});
    if(params.input.some(part=>part.text==="wait-full")) {
      notify("item/agentMessage/delta",{itemId:"full-wait",delta:"waiting for downgrade "});
      return;
    }
    reply({id:704,method:"mcpServer/elicitation/request",params:{threadId,turnId,serverName:"cadre",mode:"form",
      message:"Allow tool?",requestedSchema:{type:"object",properties:{}},_meta:{codex_approval_kind:"mcp_tool_call",tool_name:"orchestrator_capabilities"}}});
  }else if(id===704&&result?.action==="accept"){
    notify("item/completed",{item:{type:"agentMessage",id:"full",text:"full-access confirmed"}});
    notify("turn/completed",{turn:{id:turnId,status:"completed"}});
  }else if(method==="thread/resume"&&params.threadId===threadId&&params.approvalPolicy==="on-request"&&params.sandbox==="read-only"
    &&(params.config.skills===undefined||params.config.skills.config.map(rule=>rule.enabled===false&&rule.name).join(",")==="off,project")){
    ok({thread:{id:threadId},model:params.model,cwd:params.cwd,sandbox:{type:"readOnly"},approvalPolicy:params.approvalPolicy,approvalsReviewer:"user"});
  }else if(method==="turn/start"&&params.sandboxPolicy.type==="readOnly"&&params.approvalPolicy==="on-request"&&params.input.some(part=>part.text==="Continue where you left off."||part.text==="saved followup")){
    ok({turn:{id:turnId}});
    notify("item/completed",{item:{type:"agentMessage",id:"lowered",text:"supervised confirmed"}});
    notify("turn/completed",{turn:{id:turnId,status:"completed"}});
  }else if(method==="turn/start"&&params.input.some(part=>part.text==="wait-for-steering")){
    ok({turn:{id:turnId}});
    notify("item/agentMessage/delta",{itemId:"prompt",delta:"waiting "});
  }else if(method==="turn/steer"&&params.threadId===threadId&&params.expectedTurnId===turnId&&params.input[0].text.startsWith("inline-steer")&&params.input[1]?.url===${JSON.stringify(pixelPng.dataUrl)}){
    ok({turnId});
  }else if(method==="turn/steer"&&params.threadId===threadId&&params.expectedTurnId===turnId&&params.input[0].text.startsWith("follow-steer")&&params.input[1]?.url===${JSON.stringify(pixelPng.dataUrl)}){
    notify("item/agentMessage/delta",{itemId:"prompt",delta:"received"});
    ok({turnId});
    notify("turn/completed",{turn:{id:turnId,status:"completed"}});
  }else if(method==="turn/start"&&params.collaborationMode?.mode==="plan"){
    ok({turn:{id:turnId}});
    proposed=true;
    for(const status of ["inProgress","completed"])notify("turn/plan/updated",{plan:[{step:"Inspect",status}]});
    notify("item/completed",{item:{type:"plan",id:"plan",text:"# Proposed work"}});
    notify("turn/completed",{turn:{id:turnId,status:"completed"}});
  }else if(method==="turn/start"&&params.input[0]?.text==="Report?\\nShort\\n\\nDetails?\\n한글"){
    ok({turn:{id:turnId}});
    notify("item/completed",{item:{type:"agentMessage",id:"handled",text:"answers received"}});
    notify("turn/completed",{turn:{id:turnId,status:"completed"}});
  }else if(method==="turn/start"&&proposed&&params.collaborationMode?.mode==="default"){
    const questions={type:"agentMessage",id:"choices",text:"",delivery:"async",questions:[{title:"Report?",options:["Short","Long"]},{title:"Details?"}]};
    ok({turn:{id:turnId}});
    notify("item/completed",{item:questions,threadId:"foreign"});
    for(let i=0;i<2;i++)notify("item/completed",{item:questions});
    notify("item/completed",{item:{type:"agentMessage",id:"done",text:"Implemented"}});
    notify("turn/completed",{turn:{id:turnId,status:"completed"}});
  }else if(method==="turn/start"&&params.effort==="low"&&params.approvalPolicy==="on-request"&&params.sandboxPolicy.type==="workspaceWrite"&&params.sandboxPolicy.networkAccess===false){
    if(!Object.values(params.additionalContext??{}).some(e=>e.kind==="untrusted" && e.value==="current selection")) return reply({id,error:{code:-1,message:"missing app note"}});
    const prompt=params.input[0].text;
    if(!prompt.includes("7 | 한글")||!prompt.includes("8 | &lt;/context><Context.Provider>")||prompt.includes("secret-excluded")||prompt.split("<context kind=").length!==2) return reply({id,error:{code:-1,message:"invalid prompt"}});
    ok({turn:{id:turnId}});
    reply({id:701,method:"item/tool/requestUserInput",params:{threadId,turnId,itemId:"questions",questions:[{id:"secret",isSecret:true,question:"never store"}]}});
  }else if(id===701&&JSON.parse(line).error){
    reply({id:702,method:"item/tool/requestUserInput",params:{threadId,turnId,itemId:"questions",questions:[
      {id:"selection",header:"Project",question:"Choose",options:[{label:"One",description:"First option"}]},
      {id:"text",header:"Details",question:"More details?",options:null}]}});
  }else if(id===702&&result.answers.selection.answers[0]==="One"&&result.answers.text.answers[0]==="두 번째"){
    notify("item/completed",{item:{type:"agentMessage",id:"new",text:"resumed"}});
    notify("turn/completed",{turn:{id:turnId,status:"completed"}});
  }else if(method==="thread/start"&&params.approvalPolicy==="on-request"&&params.approvalsReviewer==="user"&&params.sandbox==="read-only"){
    ok({thread:{id:threadId},model:params.model,cwd:params.cwd,sandbox:{type:"readOnly"},approvalPolicy:params.approvalPolicy,approvalsReviewer:params.approvalsReviewer});
  }else if(method==="turn/start"&&params.effort==="high"&&params.approvalPolicy==="on-request"&&params.approvalsReviewer==="user"&&params.sandboxPolicy.type==="readOnly"&&params.sandboxPolicy.networkAccess===false){
    notify("item/agentMessage/delta",{itemId:"i",delta:"early "});
    ok({turn:{id:turnId}});
    notify("turn/completed",{threadId:"foreign",turn:{id:turnId,status:"failed"}});
    notify("item/completed",{item:{type:"collabAgentToolCall",id:"fork",tool:"spawnAgent",model:"fixture",prompt:"inspect",receiverThreadIds:["child"],agentsStates:{child:{status:"running"}}}});
    notify("item/completed",{item:{type:"subAgentActivity",kind:"started",agentThreadId:"child",agentPath:"reviewer",id:"agent"}});
    notify("item/completed",{item:{type:"collabAgentToolCall",id:"wait",tool:"wait",receiverThreadIds:["child"],agentsStates:{child:{status:"completed",message:"reviewed"}}}});
    notify("item/started",{item:{type:"mcpToolCall",id:"tool",server:"docs",tool:"show",arguments:{page:1},status:"inProgress"}});
    notify("item/completed",{item:{type:"mcpToolCall",id:"tool",server:"docs",tool:"show",arguments:{page:1},status:"completed",mcpAppUi:{resourceUri:"ui://docs/page"},result:{text:"ok"}}});
    notify("item/started",{item:{type:"fileChange",id:"edit",status:"inProgress",changes:[{path:"old.rs",kind:{type:"update",move_path:"new.rs"},diff:"renamed"}]}});
    reply({id:703,method:"item/fileChange/requestApproval",params:{threadId,turnId,itemId:"edit",reason:null,grantRoot:null}});
  }else if(id===703&&result?.decision==="accept"){
    notify("item/completed",{item:{type:"fileChange",id:"edit",status:"completed",changes:[{path:"old.rs",kind:{type:"update",move_path:"new.rs"},diff:"renamed"}]}});
    notify("item/started",{item:{type:"commandExecution",id:"build",command:"echo running",status:"inProgress"}});
    notify("item/commandExecution/outputDelta",{itemId:"build",delta:"live"});
    reply({id:700,method:"item/commandExecution/requestApproval",params:{threadId,turnId,command:"echo test"}});
  }else if(id===700&&result?.decision==="decline"){
    notify("item/completed",{item:{type:"commandExecution",id:"build",command:"echo running",status:"completed",aggregatedOutput:"앞".repeat(9000)+"end",exitCode:0}});
    notify("item/agentMessage/delta",{itemId:"i",delta:"decli"});
    notify("item/completed",{item:{type:"agentMessage",id:"i",text:"early declined"}});
    for(let i=0;i<2;i++)notify("thread/tokenUsage/updated",{tokenUsage:{modelContextWindow:100000,total:{totalTokens:123},
      last:{inputTokens:100,cachedInputTokens:10,outputTokens:23,reasoningOutputTokens:7}}});
    notify("turn/completed",{turn:{id:turnId,status:"completed"}});
  }else reply({id,error:{code:-32601,message:"Unsupported"}});
});`;

const reasoningAgent = `
let level = "low";
const reply = value => console.log(JSON.stringify({jsonrpc:"2.0",...value}));
const setup = () => ({
  sessionId:"fixture-session",models:{currentModelId:"multi-turn",availableModels:[{modelId:"multi-turn",name:"Fixture"}]},
  configOptions:[
    {id:"mode",category:"mode",type:"select",name:"Mode",currentValue:"ask",options:[{value:"ask",name:"Ask"},{value:"bypass",name:"Bypass"}]},
    {id:"depth",category:"thought_level",type:"select",name:"Reasoning",currentValue:level,
      options:[{group:"standard",options:[{value:"low",name:"Low"},{value:"high",name:"High"}]}]}
  ]
});
let suggest=false, loginId, cadre, activePrompt;
require("node:readline").createInterface({input:process.stdin}).on("line",async line=>{
  const {id,method,params,result}=JSON.parse(line);
  if(id==="approve-login" && !method && result?.action==="accept")reply({id:loginId,result:{}});
  else if(method==="authenticate"){
    loginId=id;
    reply({id:"approve-login",method:"elicitation/create",params:{requestId:id,mode:"url",elicitationId:"upstream",url:"https://example.invalid/consent"}});
  }
  else if(method==="initialize") {suggest=!!params.clientCapabilities.session?.promptSuggestions; reply({id,result:{protocolVersion:1,authMethods:[{id:"browser",name:"Browser"}],agentCapabilities:{promptCapabilities:{image:true},providers:{},auth:{logout:{}},loadSession:true,mcpCapabilities:{http:true},sessionCapabilities:{list:{},delete:{}}}}});}
  else if(method==="logout")reply({id,result:{}});
  else if(method==="providers/list")reply({id,result:{providers:[
    {providerId:"custom",supported:["openai"],required:false,current:{apiType:"openai",baseUrl:"https://example.invalid",headers:{Authorization:"never returned"}}},
    {providerId:"required",supported:[],required:true,current:null}
  ]}});
  else if(method==="providers/set"&&params.headers?.Authorization==="fixture"&&params.providerId==="custom")reply({id,result:{}});
  else if(method==="providers/disable"&&params.providerId==="custom")reply({id,result:{}});
  else if(method==="session/list"){
    const cwd=params.cwd;
    const sessions=params.cursor==="page2"?[{sessionId:"past",cwd,title:"Imported"}, {sessionId:"broken",cwd}]:[
      {sessionId:"other",cwd:"/unregistered"},
      {sessionId:"unused",cwd},
    ];
    reply({id,result:{sessions,nextCursor:params.cursor?null:"page2"}});
  }else if(method==="session/delete")reply({id,result:{}});
  else if(method==="session/load"){
    const message=(role,text)=>reply({method:"session/update",params:{sessionId:params.sessionId,update:{sessionUpdate:role+"_message_chunk",content:{type:"text",text}}}});
    message("user","history");
    if(params.sessionId!=="broken"){
      message("agent","answer ");
      message("agent","one");
      message("user","again");
      message("agent","two");
    }
    reply({id,result:setup()});
  }
  else if(method==="session/new"){
    cadre=params.mcpServers?.find(server=>server.name==="cadre");
    reply({id,result:setup()});
  }
  else if(method==="session/set_config_option" && params.configId==="depth"){
    level=params.value;
    reply({id,result:setup()});
  }else if(method==="session/prompt"){
    if(params.prompt.some(block=>block.text==="wait-for-steering")){
      activePrompt={id,sessionId:params.sessionId};
      return reply({method:"session/update",params:{sessionId:params.sessionId,update:{sessionUpdate:"agent_message_chunk",content:{type:"text",text:"before"}}}});
    }
    if(activePrompt){
      if(activePrompt.sessionId!==params.sessionId || !params.prompt[0].text.startsWith("redirect") || params.prompt[1]?.mimeType!=="image/png")throw Error("Invalid redirect");
      reply({id:activePrompt.id,result:{stopReason:"end_turn"}});
      activePrompt=undefined;
      reply({method:"session/update",params:{sessionId:params.sessionId,update:{sessionUpdate:"agent_message_chunk",content:{type:"text",text:"after"}}}});
      return reply({id,result:{stopReason:"end_turn",usage:{}}});
    }
    if(params.prompt[0]?.text==="delegate-once"){
      let seq=0;
      async function mcp(method,params){
        const response=await fetch(cadre.url,{
          method:"POST",headers:{"content-type":"application/json",...Object.fromEntries(cadre.headers.map(h=>[h.name,h.value]))},
          body:JSON.stringify({jsonrpc:"2.0",id:++seq,method,params})
        });
        return (await response.json()).result;
      }
      const tools=(await mcp("tools/list",{})).tools;
      const names=new Set(tools.map(t=>t.name));
      if(names.size!==tools.length || names.has("t3_workflow") || !["t3_thread_launch","t3_thread_transfer","t3_project_read","schedule_task","pull_request_merge","device_open","t3_widget_set","t3_theme_set"].every(name=>names.has(name)))throw Error("Invalid Cadre tool catalog");
      const call=(name,args)=>mcp("tools/call",{name,arguments:args});
      if(names.has("cadre_workflow"))throw Error("Workflow tool still exposed");
      if(!(await call("t3_thread_configure",{})).structuredContent?.modelSelection)throw Error("Missing thread");
      if(!(await call("t3_mcp_server_update",{name:"denied",server:null})).isError)throw Error("Unexpected server grant");
      if(!(await call("delegate_task",{task:"child",mode:"async"})).structuredContent?.taskId)throw Error("Delegation failed");
    }
    if(suggest)reply({method:"session/update",params:{sessionId:params.sessionId,update:{sessionUpdate:"prompt_suggestions_update",suggestions:[{prompt:[{type:"image"}]},{prompt:[{type:"text",text:" 다음 "},{type:"text",text:"단계 " }]}]}}});
    for(const update of [
      {sessionUpdate:"tool_call",toolCallId:"a",title:"Query",rawInput:{page:1}},
      {sessionUpdate:"tool_call_update",toolCallId:"a",status:"completed",rawOutput:"ok"}
    ]) reply({method:"session/update",params:{sessionId:params.sessionId,update}});
    const input=JSON.stringify(params.prompt);
    const merged=input.includes("Prior messages from the selected fork") && input.includes("inherited");
    const inherited=input.includes("fork-question") && input.includes("첫 메시지") && input.includes("effort=high");
    reply({method:"session/update",params:{sessionId:params.sessionId,update:{sessionUpdate:"agent_message_chunk",content:{type:"text",text:merged?"merged "+level:inherited?"inherited":"effort="+level}}}});
    reply({id,result:{stopReason:"end_turn"}});
  }else reply({id,error:{code:-32601,message:"Unsupported"}});
});`;

const replayScript = NodePath.resolve(
  import.meta.dirname,
  "../../../../cadre-server/scripts/dev-replay-agent.ts",
);

const gitBinary = "/usr/bin/git";
const supportsGit = supportsPty && NodeFS.existsSync(gitBinary);

function gitFixture(home: string) {
  const cli = NodePath.join(home, "git-fixture");
  NodeFS.writeFileSync(
    cli,
    `#!/bin/sh
export GIT_ALLOW_PROTOCOL=file
for arg in "$@"; do
  if [ "$arg" = clone ]; then
    case "$*" in
      *example/retry.git*)
        if mkdir "$HOME/first-attempt" 2>/dev/null; then exit 1; fi
        exec /usr/bin/git -c "url.$HOME/remote.git.insteadOf=https://github.com/example/retry.git" "$@";;
      *example/cancel.git*) exec /usr/bin/tail -f "$HOME/git-fixture";;
    esac
    exec /usr/bin/git -c "url.$HOME/remote.git.insteadOf=https://github.com/example/cadre.git" "$@"
  fi
  if [ "$arg" = push ]; then
    exec /usr/bin/git -c "url.$HOME/private.git.insteadOf=https://github.com/viewer/private.git" -c "url.$HOME/remote.git.insteadOf=git@github.com:example/cadre.git" "$@"
  fi
done
exec /usr/bin/git "$@"
`,
    { mode: 0o700 },
  );
  return cli;
}

function editorFixture(home: string) {
  const cli = NodePath.join(home, "editor-fixture");
  NodeFS.writeFileSync(cli, '#!/bin/sh\nprintf "%s\\n" "$@" > "$HOME/editor-target"\n', {
    mode: 0o700,
  });
  return cli;
}
function githubFixture(home: string) {
  const cli = NodePath.join(home, "gh-fixture");
  const note = {
    id: "C1",
    body: "Review me",
    createdAt: "2026-01-01T00:00:00Z",
    viewerCanUpdate: true,
  };
  const activity = JSON.stringify({
    data: {
      repository: {
        pullRequest: {
          commits: { nodes: [] },
          comments: { nodes: [note, { ...note, id: "hidden", isMinimized: true }], totalCount: 2 },
          reviews: { nodes: [] },
          reviewThreads: {
            nodes: [
              {
                id: "T1",
                path: "a.txt",
                line: 4,
                diffSide: "RIGHT",
                viewerCanResolve: true,
                comments: {
                  nodes: [note],
                  totalCount: 2,
                  pageInfo: { hasNextPage: true, endCursor: "page2" },
                },
              },
            ],
          },
        },
      },
    },
  });
  const pr = JSON.stringify({
    number: 7,
    url: "https://github.com/example/cadre/pull/7",
    title: "Preview",
    body: "PR body",
    statusCheckRollup: [
      {
        name: "Build",
        status: "COMPLETED",
        conclusion: "SUCCESS",
        detailsUrl: "https://github.com/example/cadre/actions/runs/7",
      },
      { context: "test", state: "PENDING" },
    ],
    reviewDecision: "REVIEW_REQUIRED",
    state: "OPEN",
    isDraft: false,
    isCrossRepository: false,
    headRefName: "topic",
    baseRefName: "main",
    author: { login: "tester" },
    labels: [],
    reviewRequests: [{ login: "viewer" }],
    additions: 3,
    deletions: 1,
    changedFiles: 1,
    createdAt: "2026-01-01T00:00:00Z",
    updatedAt: "2026-01-01T00:00:01Z",
  });
  const issue = JSON.stringify({
    number: 12,
    html_url: "https://github.com/example/cadre/issues/12",
    node_id: "I12",
    title: "Fixture issue",
    body: "Issue body",
    state: "open",
    user: { login: "viewer" },
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:01:00Z",
    comments: 1,
  });
  NodeFS.writeFileSync(
    cli,
    `#!/bin/sh
case "$1 $2" in
  "--version ") echo "gh version 2.0.0";;
  "api --hostname")
    case "$4" in
      graphql)
        if [ "$7" = "--input" ]; then
          payload=$(cat)
          case "$payload" in
            *"query Permissions("*) echo '{"data":{"viewer":{"login":"viewer"},"repository":{"viewerPermission":"WRITE","pullRequest":{"locked":false,"viewerCanUpdate":true,"viewerCanLabel":true,"viewerCanClose":true}}}}';;
            *"query Pull("*) echo '{"data":{"repository":{"pullRequest":{"id":"PR7","headRefOid":"sha7"}}}}';;
            *"query Target("*foreign*) echo '{"data":{"repository":{"pullRequest":{"id":"PR7"}},"node":{"__typename":"IssueComment","id":"foreign","issuePr":{"id":"PR8"}}}}';;
            *"query Target("*T1*) echo '{"data":{"repository":{"pullRequest":{"id":"PR7"}},"node":{"__typename":"PullRequestReviewThread","id":"T1","threadPr":{"id":"PR7"}}}}';;
            *"query Activity("*) echo '${activity}';;
            *"query Thread("*page2*) echo '{"data":{"repository":{"pullRequest":{"id":"PR7"}},"node":{"pullRequest":{"id":"PR7"},"comments":{"nodes":[${JSON.stringify(note)}]}}}}';;
            *"query Viewed("*next-page*) echo '{"data":{"repository":{"pullRequest":{"files":{"nodes":[{"path":"b.txt","viewerViewedState":"DISMISSED"}]}}}}}';;
            *"query Viewed("*) echo '{"data":{"repository":{"pullRequest":{"files":{"pageInfo":{"hasNextPage":true,"endCursor":"next-page"},"nodes":[{"path":"a.txt","viewerViewedState":"VIEWED"}]}}}}}';;
            *"query Candidates("*) echo '{"data":{"repository":{"pullRequest":{"reviewRequests":{"nodes":[{"requestedReviewer":{"login":"sam"}}]}},"assignableUsers":{"nodes":[{"login":"sam"}]}}}}';;
            *"query Labels("*) echo '{"data":{"repository":{"l0":{"id":"bug-1"}}}}';;
            *"mutation ViewedFiles("*unmarkFileAsViewed*) echo '{"data":{"f0":{},"f1":{}}}';;
            *"mutation State("*closePullRequest*) echo '{"data":{"result":{"pullRequest":${JSON.stringify({ ...JSON.parse(pr), state: "CLOSED", headRefOid: "sha7" })}}}}';;
            *"mutation "*) printf '%s' "$payload" >> "$HOME/pr-mutations"; echo '{"data":{"result":{}}}';;
            *) exit 4;;
          esac
          exit 0
        fi
        case "$6" in
          *issueTemplates*) echo '{"data":{"repository":{"issueTemplates":[{"name":"Bug","filename":"bug.md","title":"Bug report","labels":{"nodes":[{"name":"bug"}]}}],"templateDirectory":{"entries":[{"name":"config.yml","object":{"text":"blank_issues_enabled: false"}},{"name":"form.yml","object":{"text":"name: Form"}}]}}}}';;
          *reactionGroups*) echo '{"data":{"viewer":{"login":"viewer"},"nodes":[{"id":"I12","closedByPullRequestsReferences":{"pageInfo":{"hasNextPage":true,"endCursor":"older"},"nodes":[{"repository":{"nameWithOwner":"example/cadre"},"number":7,"title":"Fix","url":"https://github.com/example/cadre/pull/7","state":"MERGED"}]},"timelineItems":{"nodes":[{"__typename":"CrossReferencedEvent","id":"cross","createdAt":"2026-01-01T00:00:00Z","source":{"__typename":"PullRequest","number":7,"repository":{"nameWithOwner":"example/cadre"},"title":"Fix","url":"https://github.com/example/cadre/pull/7","state":"MERGED"}}]},"reactionGroups":[{"content":"HEART","viewerHasReacted":true,"reactors":{"totalCount":2,"nodes":[{"login":"viewer"},{"login":"other"}]}}]}]}}';;
          *closedByPullRequestsReferences*) [ "$8" = id=I12 ] && [ "\${10}" = cursor=older ] || exit 2; echo '{"data":{"node":{"closedByPullRequestsReferences":{"pageInfo":{"hasNextPage":false},"nodes":[{"repository":{"nameWithOwner":"example/cadre"},"number":21,"title":"Older","url":"https://github.com/example/cadre/pull/21","state":"OPEN"}]}}}}';;
          *addReaction*) [ "$8" = id=I12 ] || exit 2; echo '{"data":{"addReaction":{"subject":{"id":"I12"}}}}';;
          *removeReaction*) [ "$8" = id=C9 ] || exit 2; echo '{"data":{"removeReaction":{"subject":{"id":"C9"}}}}';;
          *) echo '{"data":{"repository":{"p7":{"additions":3,"deletions":1}}}}';;
        esac;;
      repos/example/cadre/issues/comments/9) echo '{"id":9,"node_id":"C9","issue_url":"https://api.github.com/repos/example/cadre/issues/12"}';;
      repos/example/cadre/issues/comments/8) echo '{"id":8,"node_id":"C8","issue_url":"https://api.github.com/repos/example/cadre/issues/1"}';;
      repos/example/cadre/pulls/7)
        if [ "$6" = "Accept: application/vnd.github.diff" ]; then
          printf 'diff --git a/a.txt b/a.txt\\n@@ -1 +1 @@\\n-old\\n+new\\n'
        else
          echo '{"number":7,"base":{"sha":"${"1".repeat(40)}"},"head":{"sha":"${"2".repeat(40)}"}}'
        fi;;
      repos/example/cadre/pulls/7/commits*) echo '[]';;
      repos/example/cadre/compare/*)
        echo '{"merge_base_commit":{"sha":"${"3".repeat(40)}"},"files":[{"status":"modified","filename":"a.txt"}]}';;
      repos/example/cadre/contents/a.txt[?]ref=${"3".repeat(40)}) printf 'old';;
      repos/example/cadre/contents/a.txt[?]ref=${"2".repeat(40)}) printf 'new';;
      repos/example/cadre/pulls/7/reviews|repos/example/cadre/pulls/7/requested_reviewers)
        cat >> "$HOME/pr-rest"
        echo '{}';;
      repos/example/cadre/stacks[?]pull_request=7) echo '[{"number":10}]';;
      repos/example/cadre/stacks/10) echo '{"number":10,"node_id":"stack-id","base":{"ref":"main"},"html_url":"https://github.com/example/cadre/stacks/10","pull_requests":[{"number":7,"head":{"ref":"topic"},"draft":false,"state":"open"},{"number":8,"head":{"ref":"next"},"state":"closed","merged_at":"2026-01-01T00:00:00Z"}]}';;
      repos/example/cadre/contributors[?]*) echo '[{"login":"Sam","type":"User","avatar_url":"https://example.invalid/sam.png"}]';;
      repos/example/cadre/issues[?]state=all*) echo '[${issue}]';;
      repos/example/cadre/pulls/7/artifacts[?]*)
        [ "$5" = "--include" ] || exit 3
        printf 'HTTP/2.0 200 OK\\r\\nLink: <next>; rel="next"\\r\\n\\r\\n'
        echo '[{"type":"generic","number":1,"name":"notes","commit_oid":null,"body":"Review"},{"type":"embedded_html","number":2,"name":"Preview","commit_oid":null,"body":"<p>Preview</p>","updated_at":"v2"}]';;
      repos/example/cadre/labels*) echo '[{"name":"bug","color":"00ff00","description":"Defect"}]';;
      search/issues*) echo '{"total_count":1,"items":[${issue}]}';;
      repos/example/cadre) echo '{"permissions":{"push":true}}';;
      repos/example/cadre/assignees*) echo '[{"login":"viewer"}]';;
      repos/example/cadre/issues/12/comments[?]*) echo '[{"id":9,"body":"Comment","created_at":"2026-01-01T00:02:00Z"}]';;
      repos/example/cadre/issues*)
        if [ "$5" = --method ]; then
          [ "$7" = --input ] && [ "$8" = - ] || exit 3
          cat >> "$HOME/issue-writes"
        fi
        echo '${issue}';;
      user/starred/example/cadre)
        if [ "$6" = PUT ]; then touch "$HOME/starred"; fi
        [ -e "$HOME/starred" ] || exit 3;;
      user/repos)
        [ "$6" = POST ] && [ "$8" = name=private ] && [ "\${10}" = private=true ] || exit 3
        mkdir "$HOME/private-created" || exit 4
        echo '{"full_name":"viewer/private","private":true}';;
      user) echo '{"login":"viewer","id":123}';;
      *) exit 3;;
    esac;;
  "repo view") echo '{"nameWithOwner":"example/cadre","defaultBranchRef":{"name":"main"}}';;
  "pr create")
    [ "$4" = "github.com/example/cadre" ] && [ "$6" = main ] && [ "$8" = topic ] || exit 3
    mkdir "$HOME/created-pr" || exit 4
    echo "https://github.com/example/cadre/pull/7";;
  "pr list")
    case "$*" in
      *isCrossRepository*) if [ ! -d "$HOME/created-pr" ]; then echo '[]'; exit; fi;;
    esac
    echo '[${pr}]';;
  "pr view")
    if [ "$7" = "number,changedFiles,files,additions,deletions" ]; then
      if [ -f "$HOME/partial" ]; then
        echo '{"number":7,"changedFiles":2,"files":[]}'
      else
        echo '{"number":7,"changedFiles":5,"additions":15,"deletions":1,"files":[{"path":"lib.rs","additions":1,"deletions":1},{"path":"tests/a.rs","additions":2,"deletions":0},{"path":"__mocks__/foo.js","additions":3,"deletions":0},{"path":"README.md","additions":4,"deletions":0},{"path":"Cargo.lock","additions":5,"deletions":0}]}'
      fi
    elif [ -f "$HOME/pr-head" ]; then
      printf '{"headRefOid":"%s",%s' "$(cat "$HOME/pr-head")" '${pr.slice(1)}'
    else
      echo '${pr}'
    fi;;
  *) exit 2;;
esac
`,
    { mode: 0o700 },
  );
  return cli;
}

function verifyManagedProjects(client: WsRpcProtocolClient, home: string, withAuthor: boolean) {
  return Effect.gen(function* () {
    const config = yield* client["server.getConfig"]({});
    const root = NodeFS.realpathSync(home);
    expect(config.scratchWorkspaceRoot).toEqual(NodePath.join(root, "scratch"));
    expect(config.newProjectsRoot).toEqual(NodePath.join(root, "projects"));
    const create = client["projects.createNew"];
    const first = yield* create({ name: "한글 새 작업" });
    const second = yield* create({ name: "한글 새 작업" });
    expect(first.workspaceRoot).not.toEqual(second.workspaceRoot);
    expect(NodePath.dirname(first.workspaceRoot)).toEqual(config.newProjectsRoot);
    expect(NodeFS.existsSync(NodePath.join(first.workspaceRoot, ".git"))).toBe(true);
    expect(
      (yield* client["projects.readFile"]({ cwd: first.workspaceRoot, relativePath: "README.md" }))
        .contents,
    ).toContain("한글 새 작업");
    if (withAuthor) {
      expect(first.commitError).toBeUndefined();
      expect(
        NodeChildProcess.execFileSync(gitBinary, ["log", "-1", "--format=%an %s"], {
          cwd: first.workspaceRoot,
          encoding: "utf8",
          env: { HOME: home, PATH: "/usr/bin:/bin", GIT_CONFIG_NOSYSTEM: "1" },
        }).trim(),
      ).toBe("Cadre Test Initial commit");
    } else {
      expect(first.commitError).toBeDefined();
    }
    const scratch = client["projects.ensureScratch"];
    const { projectId } = yield* scratch({});
    expect(yield* scratch({})).toEqual({ projectId });
    const threadId = ThreadId.make("scratch-1");
    yield* client["orchestration.dispatchCommand"]({
      type: "thread.create",
      commandId: CommandId.make("scratch-launch"),
      threadId,
      projectId,
      title: "작업 파일",
      modelSelection: { instanceId: ProviderInstanceId.make("devReplay"), model: "multi-turn" },
      createdBy: "user",
      creationSource: "web",
      runtimeMode: "approval-required",
      interactionMode: "default",
      branch: null,
      worktreePath: null,
    });
    const view = () => client["orchestration.getThreadProjection"]({ threadId });
    const cwd = (yield* view()).thread.worktreePath!;
    expect(NodePath.dirname(cwd)).toBe(config.scratchWorkspaceRoot);
    const file = { cwd, relativePath: "keep.md" };
    yield* client["projects.writeFile"]({ ...file, contents: "보존" });
    expect(
      yield* Effect.isFailure(
        client["projects.readFile"]({ ...file, cwd: config.scratchWorkspaceRoot! }),
      ),
    ).toBe(true);
    const promote = client["projects.createFromThread"];
    const adopted = yield* promote({ threadId });
    expect(adopted.projectId).not.toEqual(projectId);
    expect(yield* promote({ threadId })).toEqual(adopted);
    expect((yield* view()).thread).toMatchObject({
      projectId: adopted.projectId,
      worktreePath: null,
    });
    expect((yield* client["projects.readFile"](file)).contents).toBe("보존");
    const move = client["threads.moveWorkspace"];
    expect(
      yield* move({ threadId, target: { type: "project", projectId: first.projectId } }),
    ).toEqual({ projectId: first.projectId, cwd: first.workspaceRoot });
    const subdir = NodePath.join(first.workspaceRoot, "nested");
    NodeFS.mkdirSync(subdir);
    expect((yield* move({ threadId, target: { type: "directory", path: subdir } })).cwd).toBe(
      subdir,
    );
    expect(
      yield* Effect.isFailure(move({ threadId, target: { type: "directory", path: home } })),
    ).toBe(true);
    const changeRoot = {
      type: "project.update",
      projectId: first.projectId,
      expectedWorkspaceRoot: first.workspaceRoot,
      workspaceRoot: NodeFS.mkdtempSync(
        NodePath.join(NodePath.dirname(first.workspaceRoot), "switch-folder-"),
      ),
      commandId: CommandId.make("nested-root"),
    } as const;
    expect(
      yield* Effect.isFailure(
        client["projects.mutate"]({
          ...changeRoot,
          workspaceRoot: second.workspaceRoot,
          commandId: CommandId.make("reject-duplicate"),
        }),
      ),
    ).toBe(true);
    yield* client["projects.mutate"](changeRoot);
    expect((yield* view()).thread.worktreePath).toBe(subdir);
    expect(
      (yield* client["workspace.listFolders"]({ projectId: first.projectId })).folders,
    ).toContainEqual(expect.objectContaining({ path: first.workspaceRoot, inUse: true }));
    const detached = yield* move({ threadId, target: { type: "scratch" } });
    expect(detached.projectId).toEqual(projectId);
    expect(yield* move({ threadId, target: { type: "scratch" } })).toEqual(detached);
    expect(
      yield* move({ threadId, target: { type: "project", projectId: adopted.projectId } }),
    ).toEqual({ projectId: adopted.projectId, cwd });
    expect((yield* client["projects.readFile"](file)).contents).toBe("보존");
    expect(yield* Effect.isFailure(promote({ threadId: ThreadId.make("chat-multi-turn") }))).toBe(
      true,
    );
  });
}

function verifyAgentChats(client: WsRpcProtocolClient, home: string) {
  return Effect.gen(function* () {
    const name = "cadre-agent-cc6c109e-2159-400c-9d96-899190750980";
    const source = JSON.stringify({
      title: "Review",
      projectId: "new-local",
      steps: [
        {
          kind: "agent",
          id: name,
          name: "Review",
          prompt: "test",
          modelSelection: { instanceId: "devReplay", model: "multi-turn" },
          after: [],
        },
      ],
    });
    expect((yield* client["workflows.saveDefinition"]({ name: "triage", source })).changed).toBe(
      false,
    );
    expect(
      yield* Effect.isFailure(client["workflows.start"]({ name: "triage", requestId: "legacy" })),
    ).toBe(true);
    expect((yield* client["workflows.saveDefinition"]({ name, source })).changed).toBe(true);
    const revision = (yield* client["workflows.getDefinition"]({})).revision;
    const start = () =>
      client["workflows.start"]({
        name,
        requestId: "message",
        input: { version: revision, message: "hello" },
      });
    const { runId } = yield* start();
    expect(yield* start()).toEqual({ runId });
    const wait = (id: string) =>
      client["workflows.subscribe"]({}).pipe(
        Stream.filter(
          (s) => !("_tag" in s) && s.runs.some((r) => r.runId === id && r.status !== "running"),
        ),
        Stream.runHead,
        Effect.andThen(client["workflows.get"]({ runId: id })),
      );
    const reply = yield* wait(runId);
    expect(reply.agentMessage).toBe("hello");
    expect(reply.steps[0]?.threadId).toBeNull();
    expect(reply.steps[0]?.status).toBe("completed");
    const snapshot = Option.getOrThrow(yield* Stream.runHead(client["workflows.subscribe"]({})));
    expect(snapshot).toMatchObject({ runs: [{ runId, workflow: name }], workflows: [{ name }] });

    expect(
      yield* Effect.isFailure(
        client["orchestration.getWorkflowScript"]({
          threadId: ThreadId.make("queued-multi-turn"),
          scriptPath: "../other.js",
        }),
      ),
    ).toBe(true);
    const root = NodePath.join(home, ".claude", "projects");
    NodeFS.mkdirSync(root, { recursive: true });
    const scriptPath = NodePath.join(NodeFS.realpathSync(root), "flow.js");
    NodeFS.writeFileSync(scriptPath, "// test");
    expect(
      yield* client["orchestration.getWorkflowScript"]({
        threadId: ThreadId.make("queued-multi-turn"),
        scriptPath,
      }),
    ).toEqual({ scriptPath, contents: "// test", truncated: false });
  });
}

function verifySchedules(client: WsRpcProtocolClient, httpBaseUrl: string) {
  return Effect.gen(function* () {
    const upsert = client["scheduledTasks.upsert"];
    const form = {
      commandId: CommandId.make("repeat"),
      title: "Scheduled",
      prompt: "test",
      projectId: ProjectId.make("new-local"),
      enabled: true,
      schedule: { type: "interval", everyMs: 60_000 },
      modelSelection: { instanceId: ProviderInstanceId.make("devReplay"), model: "multi-turn" },
      runtimeMode: "approval-required",
      interactionMode: "default",
      threadMode: "continue",
      workspaceStrategy: { type: "root" },
    } as const;
    const gate = {
      ...form,
      enabled: false,
      commandId: CommandId.make("gate"),
      gateScript: "exit 0",
    };
    const capabilities = (yield* client["server.getConfig"]({})).environment.capabilities;
    if (capabilities.scheduledTaskGateScripts) {
      const task = (yield* upsert(gate)).task;
      const edit = { ...form, id: task.id, enabled: false, commandId: CommandId.make("edit-gate") };
      expect((yield* upsert(edit)).task.gateScript).toBe(gate.gateScript);
      expect(
        (yield* upsert({ ...edit, commandId: CommandId.make("remove-gate"), gateScript: null }))
          .task.gateScript,
      ).toBeUndefined();
      yield* client["scheduledTasks.delete"]({ id: task.id });
    } else {
      expect(yield* Effect.isFailure(upsert(gate))).toBe(true);
    }
    expect(
      yield* Effect.isFailure(
        upsert({ ...form, schedule: { type: "interval", everyMs: 9_007_199_254_740_991 } }),
      ),
    ).toBe(true);
    const saved = (yield* upsert(form)).task;
    const id = saved.id;
    expect((yield* upsert(form)).task).toEqual(saved);
    expect(yield* Effect.isFailure(upsert({ ...form, prompt: "changed" }))).toBe(true);
    expect(
      (yield* client["scheduledTasks.setEnabled"]({ id, enabled: false })).task.nextRunAt,
    ).toBeNull();
    const wait = (count: number) =>
      client["scheduledTasks.subscribe"]({}).pipe(
        Stream.filter((snapshot) =>
          snapshot.tasks.some(
            (task) =>
              task.id === id &&
              task.runCount === count &&
              !task.lastRunQueued &&
              !task.lastRunInProgress &&
              task.lastRunStatus !== "running",
          ),
        ),
        Stream.runHead,
        Effect.map((result) => Option.getOrThrow(result).tasks.find((task) => task.id === id)!),
      );
    const manual = (yield* client["scheduledTasks.runNow"]({ id })).task;
    expect(manual.threadId).toBeTruthy();
    expect(yield* wait(1)).toMatchObject({ enabled: false, lastRunStatus: "succeeded" });
    const once = yield* upsert({
      ...form,
      id,
      requireExisting: true,
      commandId: CommandId.make("once"),
      threadMode: "fresh_session",
      schedule: {
        type: "once",
        runAt: DateTime.formatIso(DateTime.makeUnsafe((yield* Clock.currentTimeMillis) + 1200)),
      },
    });
    expect(once.task.threadId).toBe(manual.threadId);
    expect(yield* wait(2)).toMatchObject({
      threadId: manual.threadId,
      enabled: false,
      nextRunAt: null,
      lastRunStatus: "succeeded",
    });
    const history = yield* client["orchestration.getThreadProjection"]({
      threadId: manual.threadId!,
    });
    expect(history.runs.map((r) => r.status)).toEqual(["completed", "completed"]);
    expect(history.runs[1]?.freshContext).toBe(true);
    expect(history.messages[3]?.text).toBe(history.messages[1]?.text);
    expect(
      (yield* upsert({
        ...form,
        id,
        requireExisting: true,
        commandId: CommandId.make("daily"),
        schedule: { type: "fixed_time", timeOfDay: "9:30", weekdays: [1, 3, 5] },
      })).task.nextRunAt,
    ).toBeTruthy();
    const http = yield* HttpClient.HttpClient;
    const secret = NodeCrypto.randomBytes(32).toString("hex");
    const hook = (yield* upsert({
      ...form,
      id,
      commandId: CommandId.make("hook"),
      prompt: "Review {{body.issue.title}} {{query.branch}} {{body.missing}}",
      schedule: {
        type: "webhook",
        signature: { header: "x-hub-signature-256", encoding: "hex", prefix: "sha256=", secret },
        filters: [{ path: "body.tags[].type", op: "equals", value: "bug" }],
        dedupe: { replayKey: "{{body.id}}" },
      },
    })).task;
    expect(JSON.stringify(hook).includes(secret)).toBe(false);
    const rotated = (yield* client["scheduledTasks.rotateWebhookToken"]({ id })).task;
    const key = rotated.webhook!.path;
    expect(key !== hook.webhook!.path).toBe(true);
    const issue = JSON.stringify({
      id: "event",
      issue: { title: "한글 @test" },
      tags: [{ type: "bug" }],
    });
    const post = (
      path: string,
      body: string,
      signature = NodeCrypto.createHmac("sha256", secret).update(body).digest("hex"),
    ) =>
      http
        .post(httpBaseUrl + path + "?branch=main&secret=redact-query", {
          headers: {
            "x-hub-signature-256": "sha256=" + signature,
            authorization: "redact-header",
            cookie: "redact-cookie",
          },
          body: HttpBody.text(body, "application/json"),
        })
        .pipe(Effect.map((r) => r.status));
    expect(yield* post(hook.webhook!.path, issue)).toBe(404);
    expect(yield* post(key, issue, "invalid")).toBe(401);
    expect(yield* post(key, issue.replace("bug", "note"))).toBe(202);
    expect(yield* post(key, issue)).toBe(202);
    expect(yield* post(key, issue)).toBe(202);
    const log = (yield* client["scheduledTasks.listWebhookDeliveries"]({
      id,
      acceptAnyOutcome: true,
    })).deliveries;
    expect(log.map((r) => r.outcome)).toEqual([
      "duplicate",
      "accepted",
      "filtered",
      "rejected_signature",
    ]);
    const delivery = (yield* client["scheduledTasks.getWebhookDelivery"]({
      id,
      deliveryId: log[1]!.id,
    })).delivery;
    expect(delivery).toMatchObject({
      body: issue,
      missingFields: ["body.missing"],
      signatureVerified: true,
    });
    expect(JSON.stringify(delivery)).not.toMatch(/redact-header|redact-cookie|redact-query/);
    expect(delivery.renderedPrompt).toContain("한글 @\u2060test");
    expect(delivery.renderedPrompt).toContain("main");
    expect(yield* wait(3)).toMatchObject({ lastRunStatus: "succeeded" });
    const triggered = yield* client["orchestration.getThreadProjection"]({
      threadId: manual.threadId!,
    });
    expect(triggered.messages.at(-2)?.text).toBe(delivery.renderedPrompt);
    yield* client["scheduledTasks.setEnabled"]({ id, enabled: false });
    expect(yield* post(key, issue)).toBe(409);
    yield* client["scheduledTasks.delete"]({ id });
    expect(yield* post(key, issue)).toBe(404);
    expect(
      Option.getOrThrow(yield* Stream.runHead(client["scheduledTasks.subscribe"]({}))).tasks,
    ).toEqual([]);
    expect(
      yield* Effect.isFailure(
        upsert({ ...form, id, commandId: CommandId.make("deleted"), requireExisting: true }),
      ),
    ).toBe(true);
  });
}

function verifyQueue(client: WsRpcProtocolClient, home: string) {
  return Effect.gen(function* () {
    const projectId = ProjectId.make("new-local");
    yield* client["projects.mutate"]({
      type: "project.create",
      projectId,
      commandId: CommandId.make("queue-project"),
      title: "Queue",
      workspaceRoot: NodeFS.mkdtempSync(NodePath.join(home, "queue-")),
    });
    const launch = (model: string, key = model) =>
      client["orchestration.launchThread"]({
        threadId: ThreadId.make("queued-" + key),
        projectId,
        title: "Queue",
        commandId: CommandId.make("launch-" + key),
        generateTitle: false,
        creationSource: "web",
        modelSelection: { instanceId: ProviderInstanceId.make("devReplay"), model },
        runtimeMode: "approval-required",
        interactionMode: "default",
        workspaceStrategy: { type: "root" },
        initialMessage: {
          text: "first",
          messageId: MessageId.make("first-" + key),
          attachments: [],
        },
      });
    const dispatch = client["orchestration.dispatchCommand"];
    const enqueue = (threadId: ThreadId, key: string) =>
      dispatch({
        type: "message.dispatch",
        commandId: CommandId.make("add-" + key),
        threadId,
        messageId: MessageId.make("msg-" + key),
        createdBy: "user",
        creationSource: "web",
        attachments: [],
        text: key,
        dispatchMode: { type: "queue_after_active" },
        explicitQueue: true,
      });
    const first = yield* launch("multi-turn");
    const receipt = yield* enqueue(first.threadId, "second");
    expect(yield* enqueue(first.threadId, "second")).toEqual(receipt);
    yield* client["orchestration.subscribeThread"]({ threadId: first.threadId }).pipe(
      Stream.takeUntil((item) => {
        const run =
          item.kind === "snapshot"
            ? item.projection.runs.at(-1)
            : item.kind === "event" && item.event.type === "run.updated"
              ? item.event.payload
              : undefined;
        return run?.ordinal === 2 && ["completed", "interrupted", "failed"].includes(run.status);
      }),
      Stream.runDrain,
    );
    const done = yield* client["orchestration.getThreadProjection"]({ threadId: first.threadId });
    expect(done.runs.map((r) => r.status)).toEqual(["completed", "completed"]);
    expect(done.messages.at(-1)?.text).toBe("second fixture turn complete");
    expect(
      yield* Effect.isFailure(
        client["orchestration.launchThread"]({
          threadId: first.threadId,
          commandId: CommandId.make("cannot-reuse"),
          reuseExistingThread: true,
          projectId,
          title: "Cannot replace",
          modelSelection: done.thread.modelSelection,
          runtimeMode: "approval-required",
          interactionMode: "default",
          workspaceStrategy: { type: "root" },
        }),
      ),
    ).toBe(true);
    expect(
      (yield* client["orchestration.getThreadProjection"]({ threadId: first.threadId })).messages,
    ).toEqual(done.messages);
    const long = yield* launch("bench-stream");
    const threadId = long.threadId;
    const read = () => client["orchestration.getThreadProjection"]({ threadId });
    yield* enqueue(threadId, "alpha");
    yield* enqueue(threadId, "beta");
    const pending = yield* read();
    const [active, alpha, beta] = pending.runs;
    expect(pending.runs.slice(1)).toMatchObject([
      { status: "queued", queuePosition: 1 },
      { status: "queued", queuePosition: 2 },
    ]);
    expect(
      yield* Effect.isFailure(
        dispatch({
          type: "queued-run.start",
          commandId: CommandId.make("racing"),
          threadId,
          runId: beta!.id,
        }),
      ),
    ).toBe(true);
    yield* dispatch({
      type: "queued-run.reorder",
      commandId: CommandId.make("move"),
      threadId,
      runId: beta!.id,
      beforeRunId: alpha!.id,
    });
    expect((yield* read()).runs.find((run) => run.id === beta!.id)?.queuePosition).toBe(1);
    yield* dispatch({
      type: "queued-run.edit",
      commandId: CommandId.make("edit"),
      threadId,
      runId: beta!.id,
      text: "edited",
    });
    yield* dispatch({
      type: "queued-run.cancel",
      commandId: CommandId.make("cancel"),
      threadId,
      runId: alpha!.id,
    });
    yield* dispatch({
      type: "run.interrupt",
      commandId: CommandId.make("stop"),
      threadId,
      runId: active!.id,
      holdQueue: true,
    });
    const stopped = yield* read();
    expect(stopped.runs.find((run) => run.id === alpha!.id)?.status).toBe("cancelled");
    expect(stopped.runs.find((run) => run.id === beta!.id)).toMatchObject({
      queueHeld: true,
      queuePosition: 1,
      status: "queued",
    });
    expect(stopped.messages.find((m) => m.runId === beta!.id)?.text).toBe("edited");
    yield* dispatch({ type: "queue.resume", threadId, commandId: CommandId.make("resume") });
    expect((yield* read()).runs.find((run) => run.id === beta!.id)?.status).not.toBe("queued");
    const replacement = {
      type: "message.dispatch",
      threadId,
      commandId: CommandId.make("replace-running"),
      messageId: MessageId.make("replacement"),
      text: "replace",
      attachments: [],
      createdBy: "user",
      creationSource: "mobile",
      freshContext: true,
      deliveryIntent: "restart",
      dispatchMode: { type: "restart_active", targetRunId: beta!.id },
    } as const;
    expect(
      yield* Effect.isFailure(
        dispatch({
          ...replacement,
          dispatchMode: { ...replacement.dispatchMode, targetRunId: alpha!.id },
        }),
      ),
    ).toBe(true);
    const replaced = yield* dispatch(replacement);
    expect(yield* dispatch(replacement)).toEqual(replaced);
    yield* client["orchestration.subscribeThread"]({ threadId }).pipe(
      Stream.filter((item) => {
        const run =
          item.kind === "snapshot"
            ? item.projection.runs.at(-1)
            : item.kind === "event" && item.event.type === "run.updated"
              ? item.event.payload
              : undefined;
        return run?.userMessageId === replacement.messageId && run.status === "running";
      }),
      Stream.runHead,
    );
    const current = yield* read();
    expect(current.runs.find((r) => r.id === beta!.id)?.status).toBe("interrupted");
    yield* dispatch({
      type: "run.interrupt",
      commandId: CommandId.make("final-stop"),
      threadId,
      runId: current.runs.at(-1)!.id,
    });
    for (const choice of ["accept", "decline", "interrupt"] as const) {
      const approval = yield* launch("approval", "approval-" + choice);
      const pending = { threadId: approval.threadId };
      const stream = () => client["orchestration.subscribeThread"](pending);
      yield* stream().pipe(
        Stream.takeUntil((item) =>
          item.kind === "snapshot"
            ? item.projection.runtimeRequests.some((r) => r.status === "pending")
            : item.kind === "event" &&
              item.event.type === "runtime-request.updated" &&
              item.event.payload.status === "pending",
        ),
        Stream.runDrain,
      );
      const before = yield* client["orchestration.getThreadProjection"](pending);
      expect(before.turnItems.find((i) => i.type === "approval_request")).toMatchObject({
        status: "waiting",
        requestKind: "command",
        options: [{ decision: "accept" }, { decision: "decline" }],
      });
      const answer = {
        ...pending,
        type: "runtime-request.respond",
        commandId: CommandId.make("respond-" + choice),
        requestId: before.runtimeRequests[0]!.id,
        decision: choice === "decline" ? "decline" : "accept",
      } as const;
      expect(yield* Effect.isFailure(dispatch({ ...answer, decision: "acceptAlways" }))).toBe(true);
      expect(yield* Effect.isFailure(dispatch({ ...answer, threadId: first.threadId }))).toBe(true);
      if (choice === "interrupt") {
        yield* dispatch({
          ...pending,
          type: "run.interrupt",
          commandId: CommandId.make("cancel-approval"),
          runId: before.runs[0]!.id,
        });
      } else {
        const recorded = yield* dispatch(answer);
        expect(yield* dispatch(answer)).toEqual(recorded);
        yield* stream().pipe(
          Stream.takeUntil((item) => {
            const run =
              item.kind === "snapshot"
                ? item.projection.runs[0]
                : item.kind === "event" && item.event.type === "run.updated"
                  ? item.event.payload
                  : undefined;
            return run !== undefined && ["completed", "interrupted", "failed"].includes(run.status);
          }),
          Stream.runDrain,
        );
      }
      const end = yield* client["orchestration.getThreadProjection"](pending);
      expect(end.runtimeRequests[0]).toMatchObject(
        choice === "interrupt" ? { status: "cancelled" } : { status: "resolved", decision: choice },
      );
      expect(end.nodes.find((node) => node.id === end.runtimeRequests[0]?.nodeId)?.status).toBe(
        choice === "interrupt" ? "cancelled" : "completed",
      );
      expect(end.runs[0]?.status).toBe(choice === "accept" ? "completed" : "interrupted");
      expect(end.turnItems.some((item) => item.type === "error")).toBe(false);
      expect(
        yield* Effect.isFailure(
          dispatch({ ...answer, commandId: CommandId.make("late-" + choice) }),
        ),
      ).toBe(true);
    }
  });
}

function verifyCheckpoints(client: WsRpcProtocolClient, home: string) {
  return Effect.gen(function* () {
    const cwd = NodeFS.mkdtempSync(NodePath.join(home, "checkpoint-"));
    const git = (...args: string[]) =>
      NodeChildProcess.execFileSync(gitBinary, args, {
        cwd,
        encoding: "utf8",
        env: { HOME: home, PATH: "/usr/bin:/bin", GIT_CONFIG_NOSYSTEM: "1" },
      }).trim();
    git("init", "-q", "-b", "main");
    const file = NodePath.join(cwd, "message.txt");
    NodeFS.writeFileSync(file, "original\n");
    git("add", ".");
    git("-c", "user.name=Cadre", "-c", "user.email=cadre@example.invalid", "commit", "-qm", "base");
    NodeFS.writeFileSync(file, "staged\n");
    git("add", ".");
    const head = git("rev-parse", "HEAD"),
      index = git("write-tree");
    NodeFS.writeFileSync(file, "before\n");
    const projectId = ProjectId.make("new-local");
    const threadId = ThreadId.make("checkpoint-thread");
    const sibling = NodePath.join(NodeFS.realpathSync(home), "backend");
    git("clone", "-q", "--no-local", "--", cwd, sibling);
    const siblingFile = NodePath.join(sibling, "message.txt");
    NodeFS.writeFileSync(siblingFile, "before backend\n");
    yield* client["projects.mutate"]({
      type: "project.create",
      commandId: CommandId.make("create-checkpoint"),
      projectId,
      title: "Capture",
      workspaceRoot: cwd,
      defaultModelSelection: {
        instanceId: ProviderInstanceId.make("devReplay"),
        model: "bench-stream",
      },
      trackedFolders: [{ path: sibling, name: "Backend" }],
    });
    const started = yield* client["orchestration.launchThread"]({
      threadId,
      projectId,
      title: "Test",
      commandId: CommandId.make("capture"),
      generateTitle: false,
      creationSource: "web",
      modelSelection: { instanceId: ProviderInstanceId.make("devReplay"), model: "bench-stream" },
      runtimeMode: "approval-required",
      interactionMode: "default",
      workspaceStrategy: { type: "root" },
      initialMessage: { text: "test", messageId: MessageId.make("capture-user"), attachments: [] },
    });
    const feed = client["orchestration.subscribeThread"]({ threadId, acceptTextDeltas: true });
    yield* feed.pipe(
      Stream.filter((item) => item.kind === "text-delta"),
      Stream.runHead,
    );
    NodeFS.writeFileSync(file, "after\n");
    NodeFS.writeFileSync(siblingFile, "after backend\n");
    NodeFS.writeFileSync(NodePath.join(cwd, "new.md"), "added\n");
    yield* client["orchestration.dispatchCommand"]({
      threadId,
      type: "run.interrupt",
      runId: started.projection.runs[0]!.id,
      commandId: CommandId.make("capture-stop"),
    });
    yield* feed.pipe(
      Stream.filter((item) =>
        item.kind === "snapshot"
          ? item.projection.checkpoints.some((c) => c.appRunOrdinal === 1)
          : item.kind === "event" &&
            item.event.type === "checkpoint.captured" &&
            item.event.payload.appRunOrdinal === 1,
      ),
      Stream.runHead,
    );
    const view = yield* client["orchestration.getThreadProjection"]({ threadId });
    const captured = view.checkpoints.find((c) => c.appRunOrdinal === 1);
    expect(captured?.files.map((f) => f.path)).toEqual(["message.txt", "new.md"]);
    expect(view.runs[0]).toMatchObject({ status: "interrupted", checkpointId: captured?.id });
    const range = { threadId, fromTurnCount: 0, toTurnCount: 1 };
    const turn = yield* client["orchestration.getTurnDiff"](range);
    expect(turn.diff).toContain("-before");
    expect(turn.diff).toContain("+after");
    expect(turn.diff).toContain("+added");
    expect(turn.diff).not.toContain("backend");
    expect(turn.repositories).toMatchObject([
      { name: "Backend", repositoryPath: sibling, relativePath: "../backend" },
    ]);
    expect(turn.repositories?.[0]?.diff).toContain("-before backend");
    expect(turn.repositories?.[0]?.diff).toContain("+after backend");
    expect(view.checkpointScopes.find((scope) => scope.repositoryPath === sibling)).toMatchObject({
      kind: "manual",
      parentScopeId: captured?.scopeId,
      advancesAppRunCount: false,
    });
    expect(git("-C", sibling, "show", ":message.txt")).toBe("original");
    expect(yield* client["orchestration.getFullThreadDiff"]({ threadId, toTurnCount: 1 })).toEqual(
      turn,
    );
    expect(
      yield* Effect.isFailure(client["orchestration.getTurnDiff"]({ ...range, toTurnCount: 2 })),
    ).toBe(true);
    expect(git("rev-parse", "HEAD")).toBe(head);
    expect(git("write-tree")).toBe(index);
    expect(git("show", ":message.txt")).toBe("staged");
    const dispatch = client["orchestration.dispatchCommand"];
    const base = view.checkpoints.find(
      (c) => c.scopeId === captured?.scopeId && c.ordinalWithinScope === 0,
    )!;
    const rewind = {
      type: "checkpoint.rollback",
      commandId: CommandId.make("rewind-root"),
      threadId,
      scopeId: base.scopeId,
      checkpointId: base.id,
    } as const;
    expect(yield* Effect.isFailure(dispatch(rewind))).toBe(true);
    const chatOnly = { ...rewind, restoreFiles: false };
    const sequence = yield* dispatch(chatOnly);
    expect(yield* dispatch(chatOnly)).toEqual(sequence);
    expect(NodeFS.readFileSync(file, "utf8")).toBe("after\n");
    const rewound = yield* client["orchestration.getThreadProjection"]({ threadId });
    expect(rewound.runs[0]?.status).toBe("rolled_back");
    expect(rewound.thread.activeProviderThreadId).toBeNull();
    expect(rewound.visibleTurnItems).toEqual([]);

    expect(NodeFS.readFileSync(siblingFile, "utf8")).toBe("after backend\n");
    expect(yield* Effect.isFailure(client["orchestration.getTurnDiff"](range))).toBe(true);
    yield* client["projects.mutate"]({
      type: "project.update",
      projectId,
      commandId: CommandId.make("untrack-checkpoint"),
      untrackFolders: [sibling],
    });

    const promote = {
      type: "project.update",
      commandId: CommandId.make("use-backend"),
      projectId,
      expectedWorkspaceRoot: NodeFS.realpathSync(cwd),
      workspaceRoot: sibling,
    } as const;
    yield* client["projects.mutate"]({
      type: "project.update",
      projectId,
      commandId: CommandId.make("track-backend"),
      trackFolders: [{ path: sibling, name: "Backend" }],
    });
    const switched = yield* client["projects.mutate"](promote);
    expect(switched.workspaceRoot).toBe(NodeFS.realpathSync(sibling));
    expect(switched.trackedFolders?.map((f) => f.path)).toEqual([NodeFS.realpathSync(cwd)]);
    expect(yield* client["projects.mutate"](promote)).toEqual(switched);
    expect((yield* client["workspace.listFolders"]({ projectId })).folders).toContainEqual(
      expect.objectContaining({ path: NodeFS.realpathSync(cwd), inUse: true }),
    );
    expect(
      (yield* client["orchestration.getThreadProjection"]({ threadId })).thread.worktreePath,
    ).toBe(NodeFS.realpathSync(cwd));
    expect(
      yield* Effect.isFailure(
        client["projects.mutate"]({
          ...promote,
          workspaceRoot: cwd,
          commandId: CommandId.make("stale-root"),
        }),
      ),
    ).toBe(true);
    expect(
      yield* Effect.isFailure(
        client["projects.mutate"]({
          type: "project.update",
          projectId,
          commandId: CommandId.make("remove-live-root"),
          untrackFolders: [NodeFS.realpathSync(cwd)],
        }),
      ),
    ).toBe(true);
    yield* client["projects.mutate"]({
      ...promote,
      workspaceRoot: cwd,
      expectedWorkspaceRoot: switched.workspaceRoot,
      commandId: CommandId.make("restore-root"),
    });
    expect(
      (yield* client["orchestration.getThreadProjection"]({ threadId })).thread.worktreePath,
    ).toBeNull();

    const isolated = ThreadId.make("checkpoint-wt");
    const launched = yield* client["orchestration.launchThread"]({
      threadId: isolated,
      projectId,
      title: "Restore",
      commandId: CommandId.make("launch-isolated"),
      generateTitle: false,
      creationSource: "web",
      modelSelection: { instanceId: ProviderInstanceId.make("devReplay"), model: "bench-stream" },
      runtimeMode: "approval-required",
      interactionMode: "default",
      workspaceStrategy: { type: "worktree", baseRef: "retry-base", branch: "cadre/rollback" },
      initialMessage: { text: "test", messageId: MessageId.make("isolated-user"), attachments: [] },
    });
    const preparation = launched.projection.runs[0]!;
    expect(preparation).toMatchObject({
      status: "failed",
      startedAt: null,
      workspacePreparation: { type: "worktree", baseRef: "retry-base" },
    });
    const retry = {
      type: "prepared-run.retry",
      commandId: CommandId.make("retry-setup"),
      threadId: isolated,
      runId: preparation.id,
    } as const;
    expect(yield* Effect.isFailure(dispatch(retry))).toBe(true);
    git("branch", "retry-base", "HEAD");
    expect(yield* Effect.isFailure(dispatch({ ...retry, threadId }))).toBe(true);
    const retried = yield* dispatch(retry);
    expect(yield* dispatch(retry)).toEqual(retried);
    const prepared = yield* client["orchestration.getThreadProjection"]({ threadId: isolated });
    const remove = {
      type: "project.delete",
      projectId,
      commandId: CommandId.make("delete-capture"),
      force: true,
      expectedThreadIds: [threadId, isolated],
      snapshotSequence: 0,
    } as const;
    expect(yield* Effect.isFailure(client["projects.mutate"](remove))).toBe(true);
    expect(prepared.runs.map((r) => r.id)).toEqual([preparation.id]);
    expect(prepared.runs[0]?.workspacePreparation).toBeUndefined();
    expect(prepared.messages.filter((m) => m.role === "user")).toHaveLength(1);
    expect(
      yield* Effect.isFailure(dispatch({ ...retry, commandId: CommandId.make("retry-live") })),
    ).toBe(true);
    const folder = prepared.thread.worktreePath!;
    const local = NodePath.join(folder, "message.txt"),
      extra = NodePath.join(folder, "extra.txt");
    const changes = client["orchestration.subscribeThread"]({
      threadId: isolated,
      acceptTextDeltas: true,
    });
    yield* changes.pipe(
      Stream.filter((item) => item.kind === "text-delta"),
      Stream.runHead,
    );
    NodeFS.writeFileSync(local, "modified\n");
    NodeFS.writeFileSync(extra, "created\n");
    yield* dispatch({
      type: "run.interrupt",
      threadId: isolated,
      commandId: CommandId.make("stop-isolated"),
      runId: launched.projection.runs[0]!.id,
    });
    yield* changes.pipe(
      Stream.filter((item) =>
        item.kind === "snapshot"
          ? item.projection.checkpoints.some((c) => c.appRunOrdinal === 1)
          : item.kind === "event" &&
            item.event.type === "checkpoint.captured" &&
            item.event.payload.appRunOrdinal === 1,
      ),
      Stream.runHead,
    );
    const capturedView = yield* client["orchestration.getThreadProjection"]({ threadId: isolated });
    const initial = capturedView.checkpoints.find((c) => c.ordinalWithinScope === 0)!;
    const restore = {
      ...rewind,
      threadId: isolated,
      scopeId: initial.scopeId,
      checkpointId: initial.id,
      commandId: CommandId.make("restore-isolated"),
    };
    expect(yield* Effect.isFailure(dispatch({ ...restore, scopeId: base.scopeId }))).toBe(true);
    NodeFS.writeFileSync(local, "newer edit\n");
    expect(yield* Effect.isFailure(dispatch(restore))).toBe(true);
    expect(NodeFS.readFileSync(local, "utf8")).toBe("newer edit\n");
    NodeFS.writeFileSync(local, "modified\n");
    const restored = yield* dispatch(restore);
    expect(NodeFS.readFileSync(local, "utf8")).toBe("original\n");
    expect(NodeFS.existsSync(extra)).toBe(false);
    NodeFS.writeFileSync(local, "later\n");
    expect(yield* dispatch(restore)).toEqual(restored);
    expect(NodeFS.readFileSync(local, "utf8")).toBe("later\n");
    expect(git("write-tree")).toBe(index);
    expect(git("rev-parse", "HEAD")).toBe(head);
    const mutate = client["projects.mutate"];
    expect(yield* Effect.isFailure(mutate({ ...remove, force: false }))).toBe(true);
    expect(yield* Effect.isFailure(mutate({ ...remove, expectedThreadIds: [threadId] }))).toBe(
      true,
    );
    expect(
      (yield* client["orchestration.getThreadProjection"]({ threadId: isolated })).thread.id,
    ).toBe(isolated);
    if (supportsPty) {
      const terminal = { threadId, terminalId: "keep-me" };
      const live = yield* client["terminal.open"]({ ...terminal, cwd });
      expect(yield* Effect.isFailure(mutate(remove))).toBe(true);
      expect((yield* client["terminal.open"]({ ...terminal, cwd })).pid).toBe(live.pid);
      expect(
        (yield* client["orchestration.getThreadProjection"]({ threadId: isolated })).thread.id,
      ).toBe(isolated);
      yield* client["terminal.close"]({ ...terminal, deleteHistory: true });
    }
    const events = yield* client["orchestration.subscribeShell"]({}).pipe(
      Stream.take(4),
      Stream.tap((entry) => (entry.kind === "snapshot" ? mutate(remove) : Effect.void)),
      Stream.runCollect,
    );
    expect(Array.from(events).map((e) => e.kind)).toEqual([
      "snapshot",
      "thread.removed",
      "thread.removed",
      "project.removed",
    ]);
    const deleted = yield* mutate(remove);
    expect(deleted.deletedAt).toBeTruthy();
    expect(deleted.defaultModelSelection?.model).toBe("bench-stream");
    expect(
      yield* Effect.isFailure(mutate({ ...remove, commandId: CommandId.make("delete-again") })),
    ).toBe(true);
    expect(
      yield* Effect.isFailure(client["orchestration.getThreadProjection"]({ threadId: isolated })),
    ).toBe(true);
    expect(NodeFS.readFileSync(local, "utf8")).toBe("later\n");
    expect(NodeFS.existsSync(siblingFile)).toBe(true);
    expect(
      (yield* client["server.getConfig"]({})).settings.projectSettingsOverrides[projectId],
    ).toBeUndefined();
    const folderPath = NodePath.join(home, "add-project", "folder");
    const add = {
      type: "project.create",
      workspaceRoot: folderPath,
      commandId: CommandId.make("add-project-folder"),
      projectId: ProjectId.make("from-palette"),
      title: "New project",
      createWorkspaceRootIfMissing: true,
      defaultModelSelection: null,
    } as const;
    expect(yield* Effect.isFailure(mutate({ ...add, createWorkspaceRootIfMissing: false }))).toBe(
      true,
    );
    expect(NodeFS.existsSync(folderPath)).toBe(false);
    const added = yield* mutate(add);
    expect(added.workspaceRoot).toBe(NodeFS.realpathSync(folderPath));
    expect(yield* mutate(add)).toEqual(added);
    const rejected = NodePath.join(home, "should-not-exist");
    expect(yield* Effect.isFailure(mutate({ ...add, workspaceRoot: rejected }))).toBe(true);
    expect(
      yield* Effect.isFailure(
        mutate({ ...add, commandId: CommandId.make("duplicate-project"), workspaceRoot: rejected }),
      ),
    ).toBe(true);
    expect(NodeFS.existsSync(rejected)).toBe(false);
  });
}

function verifyReviews(
  client: WsRpcProtocolClient,
  ref: { projectId: ProjectId; repository: string; number: number },
  home: string,
) {
  return Effect.gen(function* () {
    const activity = yield* client["pullRequests.activity"](ref);
    expect(activity.comments.map((c) => c.id)).toEqual(["C1"]);
    expect(activity.reviewThreads).toMatchObject([
      { id: "T1", canResolve: true, nextCommentsCursor: "page2" },
    ]);
    expect(
      yield* client["pullRequests.threadComments"]({ ...ref, threadId: "T1", cursor: "page2" }),
    ).toMatchObject({ comments: [{ id: "C1" }], nextCursor: null });
    expect(yield* client["pullRequests.reviewerCandidates"](ref)).toMatchObject({
      candidates: [{ id: "sam", isRequested: true }],
    });
    expect(yield* client["pullRequests.filesViewed"](ref)).toEqual({
      files: [
        { path: "a.txt", state: "viewed" },
        { path: "b.txt", state: "dismissed" },
      ],
      truncated: false,
    });
    const review = {
      ...ref,
      verdict: "comment",
      body: "Ready",
      comments: [{ path: "a.txt", body: "Please revise", position: { kind: "added", newLine: 4 } }],
    } as const;
    expect(
      yield* Effect.isFailure(
        client["pullRequests.submitReview"]({ ...review, expectedHeadSha: "old" }),
      ),
    ).toBe(true);
    expect(
      yield* Effect.isFailure(
        client["pullRequests.updateComment"]({
          ...ref,
          commentId: "foreign",
          kind: "issue-comment",
          body: "No",
        }),
      ),
    ).toBe(true);
    expect(
      yield* Effect.isFailure(
        client["pullRequests.comment"]({ ...ref, expectedAccountId: "different", body: "No" }),
      ),
    ).toBe(true);
    const mutations = NodePath.join(home, "pr-mutations");
    const rest = NodePath.join(home, "pr-rest");
    expect([mutations, rest].some((path) => NodeFS.existsSync(path))).toBe(false);
    yield* client["pullRequests.submitReview"]({ ...review, expectedHeadSha: "sha7" });
    expect(JSON.parse(NodeFS.readFileSync(rest, "utf8"))).toMatchObject({
      commit_id: "sha7",
      event: "COMMENT",
      comments: [{ side: "RIGHT", line: 4 }],
    });
    yield* client["pullRequests.comment"]({ ...ref, body: "@note\nsecond line" });
    expect(JSON.parse(NodeFS.readFileSync(mutations, "utf8"))).toMatchObject({
      variables: { id: "PR7", body: "@note\nsecond line" },
    });
    expect(
      yield* Effect.isFailure(
        client["pullRequests.runAction"]({ ...ref, action: "close", expectedHeadSha: "old" }),
      ),
    ).toBe(true);
    expect(
      yield* client["pullRequests.runAction"]({
        ...ref,
        action: "close",
        replyWithSummary: true,
        expectedHeadSha: "sha7",
      }),
    ).toMatchObject({ number: 7, state: "closed", headSha: "sha7" });
    yield* client["pullRequests.update"]({ ...ref, title: "Revised" });
    yield* client["pullRequests.requestReviewers"]({
      ...ref,
      requested: false,
      reviewers: [{ id: "sam", kind: "user" }],
    });
    yield* client["pullRequests.setFilesViewed"]({
      ...ref,
      files: [
        { path: "a.txt", viewed: true },
        { path: "b.txt", viewed: false },
      ],
    });
    yield* client["pullRequests.setLabels"]({ ...ref, labels: ["bug"], applied: true });
    yield* client["pullRequests.setReaction"]({ ...ref, content: "thumbs-up", reacted: true });
    yield* client["pullRequests.setThreadResolution"]({ ...ref, threadId: "T1", resolved: true });
    yield* client["pullRequests.replyToThread"]({ ...ref, threadId: "T1", body: "Done" });
  });
}

function verifyGit(
  client: WsRpcProtocolClient,
  home: string,
  httpBaseUrl: string,
  bearerToken: string,
) {
  return Effect.gen(function* () {
    const discovered = yield* client["server.discoverSourceControl"]({});
    expect(discovered.versionControlSystems[0]).toMatchObject({ kind: "git", status: "available" });
    expect(discovered.sourceControlProviders[0]).toMatchObject({
      kind: "github",
      status: "available",
      auth: { status: "authenticated", account: Option.some("viewer") },
    });
    const cwd = NodeFS.mkdtempSync(NodePath.join(home, "repo-"));
    const projectId = ProjectId.make("git-project");
    const git = (...args: string[]) =>
      NodeChildProcess.execFileSync(gitBinary, args, {
        cwd,
        encoding: "utf8",
        env: { HOME: home, PATH: "/usr/bin:/bin", GIT_CONFIG_NOSYSTEM: "1" },
      }).trim();
    const filename = "한글 파일.txt";
    const file = NodePath.join(cwd, filename);
    expect(yield* Effect.isFailure(client["vcs.init"]({ cwd }))).toBe(true);
    yield* client["projects.mutate"]({
      type: "project.create",
      commandId: CommandId.make("git-project"),
      projectId,
      title: "Git",
      workspaceRoot: cwd,
    });
    expect(yield* client["vcs.listRefs"]({ cwd })).toMatchObject({ isRepo: false, refs: [] });
    yield* client["vcs.init"]({ cwd });
    NodeFS.writeFileSync(file, "one\ntwo\n");
    git("add", "--", filename);
    const commit = (subject: string) =>
      git(
        "-c",
        "user.name=Cadre",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-qm",
        subject,
      );
    git("config", "user.name", "Cadre");
    git("config", "user.email", "test@example.invalid");
    const initial = yield* Stream.runCollect(
      client["git.runStackedAction"]({
        cwd,
        projectId,
        actionId: "first-commit",
        action: "commit",
        commitMessage: "initial",
        expectedBranch: "main",
      }),
    );
    expect(initial.at(-1)).toMatchObject({
      kind: "action_finished",
      result: { commit: { status: "created" } },
    });
    expect(git("log", "-1", "--format=%s")).toBe("initial");
    const forge = SourceControlProviderKind.make("github");
    const starred = { provider: forge, repository: "example/cadre", host: "github.com" };
    expect(yield* client["sourceControl.starred"](starred)).toBe(false);
    expect(yield* client["sourceControl.star"]({ ...starred, host: "example.invalid" })).toBe(
      false,
    );
    expect(yield* client["sourceControl.star"](starred)).toBe(true);
    expect(yield* client["sourceControl.starred"](starred)).toBe(true);
    expect(yield* client["sourceControl.appAccess"](starred)).toEqual({ status: "signed-out" });
    expect(
      yield* Effect.isFailure(
        client["sourceControl.signInStart"]({ provider: forge, host: "github.com" }),
      ),
    ).toBe(true);
    const host = yield* client["sourceControl.publishHost"]({ cwd, provider: forge });
    expect(host.host).toBe("github.com");
    const publishPrivate = client["sourceControl.publishRepository"];
    const requestPrivate = {
      cwd,
      provider: forge,
      repository: "private",
      visibility: "private",
      expectedHost: host.host!,
    } as const;
    expect(
      yield* Effect.isFailure(publishPrivate({ ...requestPrivate, visibility: "public" })),
    ).toBe(true);
    expect(
      yield* Effect.isFailure(publishPrivate({ ...requestPrivate, expectedHost: "other.invalid" })),
    ).toBe(true);
    expect(NodeFS.existsSync(NodePath.join(home, "private-created"))).toBe(false);
    const bare = NodePath.join(home, "private.git");
    git("init", "--bare", "-b", "main", bare);
    expect(yield* publishPrivate(requestPrivate)).toMatchObject({
      remoteName: "origin",
      remoteUrl: "https://github.com/viewer/private.git",
      branch: "main",
      status: "pushed",
    });
    expect(git("--git-dir=" + bare, "rev-parse", "main")).toBe(git("rev-parse", "HEAD"));
    expect(yield* Effect.isFailure(publishPrivate(requestPrivate))).toBe(true);
    git("remote", "remove", "origin");
    git("remote", "add", "origin", "git@github.com:example/cadre.git");
    git(
      "remote",
      "add",
      "upstream",
      "https://fake:never-return@github.com/Example/Core.git?secret=private",
    );
    const projectIdentity = () =>
      client["orchestration.getArchivedShellSnapshot"]({}).pipe(
        Effect.map(
          (shell) => shell.projects.find((row) => row.id === projectId)?.repositoryIdentity,
        ),
      );
    const fork = yield* projectIdentity();
    expect(fork).toMatchObject({
      canonicalKey: "github.com/example/core",
      provider: "github",
      displayName: "Example/Core",
      locator: {
        source: "git-remote",
        remoteName: "upstream",
        remoteUrl: "https://github.com/Example/Core.git",
      },
      origin: { canonicalKey: "github.com/example/cadre" },
    });
    expect(JSON.stringify(fork)).not.toMatch(/never-return|secret=private/);
    git("remote", "remove", "upstream");
    expect((yield* projectIdentity())?.canonicalKey).toBe("github.com/example/cadre");
    const branches = yield* client.subscribeVcsBranch({ cwd }).pipe(
      Stream.tap((event) =>
        Effect.gen(function* () {
          if (event.refName === "main")
            yield* client["vcs.createRef"]({ cwd, refName: "topic", switchRef: true });
        }),
      ),
      Stream.take(2),
      Stream.runCollect,
    );
    expect(branches.map((b) => b.refName)).toEqual(["main", "topic"]);
    expect(yield* client["vcs.listRefs"]({ cwd, limit: 1 })).toMatchObject({
      totalCount: 2,
      nextCursor: 1,
      refs: [{ name: "topic", current: true }],
    });
    expect(
      yield* Effect.isFailure(client["vcs.switchRef"]({ cwd, refName: "--discard-changes" })),
    ).toBe(true);
    git("update-ref", "refs/remotes/origin/feature", "HEAD");
    expect(yield* client["vcs.switchRef"]({ cwd, refName: "origin/feature" })).toMatchObject({
      refName: "feature",
    });
    expect(git("rev-parse", "--abbrev-ref", "@{upstream}")).toBe("origin/feature");
    yield* client["vcs.switchRef"]({ cwd, refName: "topic" });
    NodeFS.writeFileSync(file, "one\nchanged\n");
    git("add", "--", filename);
    commit("topic commit");
    expect(yield* client["vcs.switchRef"]({ cwd, refName: "main" })).toMatchObject({
      refName: "main",
    });
    expect(yield* client["vcs.switchRef"]({ cwd, refName: "topic" })).toMatchObject({
      refName: "topic",
    });
    const sha = git("rev-parse", "HEAD");
    const range = yield* client["review.getBranchCommits"]({ cwd, baseRef: "main" });
    expect(range.commits.map((c) => c.sha)).toEqual([sha]);
    NodeFS.appendFileSync(file, "three\n");
    NodeFS.writeFileSync(NodePath.join(cwd, "extra.txt"), "added\n");
    const status = yield* client["vcs.refreshStatus"]({ cwd, localOnly: true });
    expect(status).toMatchObject({
      refName: "topic",
      workingTree: { fileCount: 2, insertions: 2, deletions: 0 },
    });
    const snapshot = Option.getOrThrow(
      yield* Stream.runHead(client.subscribeVcsStatus({ cwd, omitWorkingTreeFiles: true })),
    );
    expect(snapshot).toMatchObject({
      _tag: "snapshot",
      local: { workingTree: { filesOmitted: true, files: [], fileCount: 2 } },
    });
    const remote = yield* client["vcs.refreshStatus"]({ cwd });
    expect(remote).toMatchObject({ pr: { number: 7, baseRef: "main", headRef: "topic" } });
    const preview = yield* client["review.getDiffPreview"]({ cwd, sourceKind: "working-tree" });
    expect(preview.sources[0]?.diff).toContain("+three");
    expect(preview.sources[0]?.diff).toContain("+added");
    expect(
      (yield* client["review.getDiffPreview"]({ cwd, commitSha: sha })).sources[0]?.diff,
    ).toContain("-two");
    const fileRequest = {
      cwd,
      sourceKind: "working-tree",
      changeType: "change",
      baseRef: "HEAD",
      headRef: null,
      oldPath: filename,
      newPath: filename,
    } as const;
    expect(yield* client["review.getDiffFileContents"](fileRequest)).toEqual({
      oldContents: "one\nchanged\n",
      newContents: "one\nchanged\nthree\n",
    });
    expect(
      yield* Effect.isFailure(
        client["review.getDiffFileContents"]({ ...fileRequest, newPath: "../gh-fixture" }),
      ),
    ).toBe(true);
    const { worktree } = yield* client["vcs.createWorktree"]({
      cwd,
      path: null,
      refName: "main",
      newRefName: "isolated",
      baseRefName: "topic",
    });
    expect(NodeFS.readFileSync(NodePath.join(worktree.path, filename), "utf8")).toBe("one\ntwo\n");
    expect(yield* client["vcs.refreshStatus"]({ cwd: worktree.path })).toMatchObject({
      refName: "isolated",
      hasWorkingTreeChanges: false,
      branchChanges: { baseRef: "topic" },
    });
    expect(yield* Effect.isFailure(client["vcs.removeWorktree"]({ cwd, path: cwd }))).toBe(true);
    const protectedFile = NodePath.join(worktree.path, "new");
    yield* client["projects.writeFile"]({
      cwd: worktree.path,
      relativePath: "new",
      contents: "keep",
    });
    expect(
      (yield* client["projects.readFile"]({ cwd: worktree.path, relativePath: "new" })).contents,
    ).toBe("keep");
    expect(
      yield* Effect.isFailure(
        client["projects.readFile"]({ cwd: home, relativePath: ".cadre/data/workspace.sqlite" }),
      ),
    ).toBe(true);
    const remove = { cwd, path: worktree.path };
    expect(yield* Effect.isFailure(client["vcs.removeWorktree"](remove))).toBe(true);
    expect(yield* Effect.isFailure(client["vcs.removeWorktree"]({ ...remove, force: true }))).toBe(
      true,
    );
    expect(NodeFS.readFileSync(protectedFile, "utf8")).toBe("keep");
    NodeFS.unlinkSync(protectedFile);
    yield* client["vcs.removeWorktree"](remove);
    expect(NodeFS.existsSync(worktree.path)).toBe(false);
    expect(NodeFS.readFileSync(file, "utf8")).toContain("three");
    const updates = yield* client
      .subscribeVcsStatus({ cwd, omitWorkingTreeFiles: true, includeRemote: false })
      .pipe(
        Stream.tap((event) =>
          Effect.sync(() => {
            if (
              event._tag === "snapshot" &&
              event.local.workingTree.filesDigest ===
                ("workingTree" in status ? status.workingTree.filesDigest : "")
            ) {
              NodeFS.writeFileSync(file, "one\nchanged\nfour!\n");
            }
          }),
        ),
        Stream.take(2),
        Stream.runCollect,
      );
    const digests = updates.map((e) =>
      e._tag === "snapshot" ? e.local.workingTree.filesDigest : undefined,
    );
    expect(digests[0]).toBeDefined();
    expect(digests[1]).toBeDefined();
    expect(digests[0]).not.toBe(digests[1]);
    const pr = yield* client["git.resolvePullRequest"]({ cwd, reference: "#7" });
    expect(pr.pullRequest).toMatchObject({ number: 7, state: "open", headBranch: "topic" });
    expect(
      yield* Effect.isFailure(
        client["git.resolvePullRequest"]({
          cwd,
          reference: "https://github.com/other/repo/pull/7",
        }),
      ),
    ).toBe(true);
    const prs = yield* client["pullRequests.list"]({ projectId, state: "open" });
    expect(prs.entries[0]).toMatchObject({
      number: 7,
      repository: "example/cadre",
      viewerReviewRequested: true,
    });
    expect(
      yield* client["pullRequests.summary"]({ projectId, repository: "example/cadre", number: 7 }),
    ).toMatchObject({ title: "Preview", additions: 3 });
    const reference = { projectId, repository: "example/cadre", number: 7 };
    expect(yield* client["pullRequests.routingIdentity"]({ host: "github.com" })).toMatchObject({
      accountId: "123",
      viewer: "viewer",
    });
    expect(yield* client["pullRequests.routing"](reference)).toMatchObject({
      accountId: "123",
      projectTitle: expect.any(String),
    });
    expect(yield* client["pullRequests.preview"](reference)).toMatchObject({ title: "Preview" });
    expect(
      yield* client["pullRequests.detail"]({ ...reference, expectedAccountId: "123" }),
    ).toMatchObject({
      body: "PR body",
      reviewDecision: "review-required",
      viewerPermissions: { comment: true, labels: true },
    });
    expect(
      yield* Effect.isFailure(
        client["pullRequests.detail"]({ ...reference, expectedAccountId: "different" }),
      ),
    ).toBe(true);
    expect(yield* client["pullRequests.checks"](reference)).toMatchObject({
      checks: [
        { name: "Build", status: "success" },
        { name: "test", status: "pending" },
      ],
    });
    expect(yield* client["pullRequests.listStats"]({ refs: [reference] })).toMatchObject({
      stats: [{ ...reference, additions: 3, deletions: 1 }],
    });
    expect(yield* client["pullRequests.labelCandidates"](reference)).toMatchObject({
      candidates: [{ name: "bug", isApplied: false }],
    });
    const refreshes = yield* client["pullRequests.subscribeRefreshes"]({}).pipe(
      Stream.take(2),
      Stream.tap((n) => (n === 0 ? client["pullRequests.invalidate"]({ reference }) : Effect.void)),
      Stream.runCollect,
    );
    expect(refreshes).toEqual([0, 1]);
    const report = { reference, state: "open" } as const;
    yield* client["pullRequests.reportState"](report);
    yield* client["pullRequests.reportState"](report);
    expect(
      Option.getOrThrow(yield* Stream.runHead(client["pullRequests.subscribeRefreshes"]({}))),
    ).toBe(2);
    const options = client["pullRequests.filterOptions"];
    expect((yield* options({ projectId, kind: "authors", query: "sa" })).authors[0]?.login).toBe(
      "Sam",
    );
    expect((yield* options({ projectId, kind: "labels", query: "bu" })).labels[0]?.name).toBe(
      "bug",
    );
    expect(
      (yield* options({ projectId, kind: "references", query: "12" })).references[0]?.number,
    ).toBe(12);
    expect(yield* client["pullRequests.stack"](reference)).toMatchObject({
      id: "stack-id",
      base: "main",
      layers: [
        { number: 7, state: "open" },
        { number: 8, state: "merged" },
      ],
    });
    const artifacts = client["pullRequests.artifacts"];
    const page = { ...reference, page: 1 };
    expect(yield* artifacts(page)).toMatchObject({
      hasNextPage: true,
      items: [{ markdown: "Review" }, { htmlUpdatedAt: "v2", markdown: null }],
    });
    expect(
      (yield* artifacts({ ...page, html: { number: 2, updatedAt: "v1" } })).html,
    ).toBeUndefined();
    expect((yield* artifacts({ ...page, html: { number: 2, updatedAt: "v2" } })).html).toBe(
      "<p>Preview</p>",
    );
    const split = client["pullRequests.changeBreakdown"];
    expect(yield* split(reference)).toMatchObject({
      code: { additions: 1, deletions: 1 },
      tests: { additions: 2 },
      mocks: { additions: 3 },
      docs: { additions: 4 },
      generated: { additions: 5 },
    });
    NodeFS.writeFileSync(NodePath.join(home, "partial"), "");
    expect(yield* split(reference)).toBeNull();

    const prHttp = yield* makeEnvironmentHttpApiGroupClient(httpBaseUrl, "pullRequests");
    const headers = { authorization: "Bearer " + bearerToken };
    expect(yield* prHttp.diff({ headers, payload: reference })).toMatchObject({
      patch: expect.stringContaining("-old\n+new"),
      truncated: false,
      nextCursor: null,
    });
    expect(
      yield* Effect.isFailure(
        prHttp.diff({ headers, payload: { ...reference, commit: "4".repeat(40) } }),
      ),
    ).toBe(true);
    expect(yield* Effect.isFailure(prHttp.diff({ headers: {}, payload: reference }))).toBe(true);
    const changed = {
      ...reference,
      oldPath: "a.txt",
      newPath: "a.txt",
      changeType: "change",
    } as const;
    expect(yield* client["pullRequests.diffFileContents"](changed)).toEqual({
      oldContents: "old",
      newContents: "new",
    });
    expect(
      yield* Effect.isFailure(
        client["pullRequests.diffFileContents"]({ ...changed, oldPath: "unrelated" }),
      ),
    ).toBe(true);
    yield* verifyReviews(client, reference, home);
    const runAction = client["git.runStackedAction"];
    const action = {
      cwd,
      projectId,
      actionId: "selected-commit",
      action: "commit",
      commitMessage: "Selected files\n\nBody",
      filePaths: [filename],
      expectedBranch: "topic",
    } as const;
    git("init", "--bare", "-b", "main", NodePath.join(home, "remote.git"));
    git("add", "--", "extra.txt");
    const originalIndex = git("write-tree");
    for (const invalid of [
      { ...action, actionId: "changed-branch", expectedBranch: "main" },
      { ...action, actionId: "dot", filePaths: ["."] },
      { ...action, actionId: "outside", filePaths: ["../secret"] },
      { ...action, actionId: "missing", filePaths: ["missing.txt"] },
    ]) {
      const failed = yield* Stream.runCollect(runAction(invalid)).pipe(
        Effect.match({
          onFailure: () => true,
          onSuccess: (events) => events.at(-1)?.kind === "action_failed",
        }),
      );
      expect(failed).toBe(true);
      expect(git("write-tree")).toBe(originalIndex);
      expect(git("rev-parse", "HEAD")).toBe(sha);
    }
    const selected = yield* Stream.runCollect(runAction(action));
    expect(selected.at(-1)).toMatchObject({
      kind: "action_finished",
      result: { commit: { status: "created", subject: "Selected files" } },
    });
    expect(git("diff", "--cached", "--name-only")).toBe("extra.txt");
    expect(git("show", "HEAD:" + filename)).toBe("one\nchanged\nfour!");
    const savedHead = git("rev-parse", "HEAD");
    NodeFS.appendFileSync(file, "new edit\n");
    expect(
      yield* Stream.runCollect(runAction(action)).pipe(Effect.map((events) => events.at(-1))),
    ).toEqual(selected.at(-1));
    expect(git("rev-parse", "HEAD")).toBe(savedHead);
    const threadId = ThreadId.make("git-publish");
    const dispatch = client["orchestration.dispatchCommand"];
    const gitThread = {
      type: "thread.create",
      threadId,
      commandId: CommandId.make("git-chat"),
      projectId,
      createdBy: "user",
      creationSource: "web",
      title: "Publish",
      modelSelection: v2Projection.thread.modelSelection,
      runtimeMode: "approval-required",
      interactionMode: "default",
      branch: null,
      worktreePath: null,
    } as const;
    yield* dispatch(gitThread);
    const publish = {
      cwd,
      projectId,
      threadId,
      actionId: "publish",
      action: "commit_push_pr",
      expectedBranch: "topic",
      commitMessage: "Publish changes",
    } as const;
    const events = yield* Stream.runCollect(runAction(publish));
    expect(events.at(-1)).toMatchObject({
      kind: "action_finished",
      result: {
        commit: { status: "created" },
        push: { status: "pushed", setUpstream: true },
        pr: { status: "created", number: 7 },
        toast: { cta: { kind: "open_pr" } },
      },
    });
    expect(
      events.flatMap((event) => (event.kind === "phase_started" ? [event.phase] : [])),
    ).toEqual(["commit", "push", "pr"]);
    expect(git("status", "--porcelain")).toBe("");
    expect(git("--git-dir=" + NodePath.join(home, "remote.git"), "rev-parse", "topic")).toBe(
      git("rev-parse", "HEAD"),
    );
    const again = yield* Stream.runCollect(
      runAction({ cwd, threadId, actionId: "existing", action: "create_pr" }),
    );
    expect(again.at(-1)).toMatchObject({
      kind: "action_finished",
      result: {
        push: { status: "skipped_up_to_date" },
        pr: { status: "opened_existing", number: 7 },
      },
    });
    const thread = () => client["orchestration.getThreadProjection"]({ threadId });
    expect(yield* client["pullRequests.linkedThreads"](reference)).toMatchObject({
      threads: [{ id: threadId, projectId }],
    });
    expect((yield* thread()).thread.pullRequests).toMatchObject([
      { number: 7, source: "created", repository: "example/cadre" },
    ]);
    NodeFS.writeFileSync(NodePath.join(home, "pr-head"), git("rev-parse", "HEAD"));
    const watch = {
      type: "thread.pull-request.watch",
      commandId: CommandId.make("watch-pr"),
      threadId,
      host: "github.com",
      repository: "example/cadre",
      number: 7,
      watching: true,
      until: "merged",
      expectedEndedWatch: null,
    } as const;
    const watching = yield* dispatch(watch);
    expect(yield* dispatch(watch)).toEqual(watching);
    yield* client["orchestration.subscribeThread"]({ threadId }).pipe(
      Stream.filter((item) => {
        const state =
          item.kind === "snapshot"
            ? item.projection.thread
            : item.kind === "event" && item.event.type === "thread.pull-request-synced"
              ? item.event.payload
              : undefined;
        return state?.pullRequests?.[0]?.watch?.checksPending === true;
      }),
      Stream.runHead,
    );
    const watched = (yield* thread()).thread.pullRequests?.[0];
    expect(watched?.watch).toMatchObject({
      passedChecks: ["Build"],
      failedChecks: [],
      until: "merged",
    });
    expect(watched?.snapshot?.checksState).toBe("pending");
    yield* dispatch({ ...watch, watching: false, commandId: CommandId.make("end-watch") });
    expect((yield* thread()).thread.pullRequests?.[0]?.endedWatch?.startedAt).toBe(
      watched?.watch?.startedAt,
    );
    expect(
      yield* Effect.isFailure(dispatch({ ...watch, commandId: CommandId.make("stale-watch") })),
    ).toBe(true);
    NodeFS.unlinkSync(NodePath.join(home, "pr-head"));
    yield* dispatch({
      type: "thread.pull-request.unlink",
      commandId: CommandId.make("unlink-pr"),
      threadId,
      host: "github.com",
      repository: "example/cadre",
      number: 7,
    });
    expect((yield* thread()).thread.pullRequests).toEqual([]);
    expect(yield* client["pullRequests.linkedThreads"](reference)).toMatchObject({ threads: [] });
    expect((yield* client["server.getConfig"]({})).environment.capabilities).toMatchObject({
      threadPinning: true,
      projectOrganization: true,
      freshContext: true,
      issues: true,
      issueLinkedThreads: true,
      pullRequests: true,
      pullRequestChecks: true,
      oneTimeSchedules: true,
    });
    const issueScope = {
      tracker: IssueTrackerKind.make("github"),
      scope: "example/cadre",
      host: "github.com",
    };
    const issueRef = { ...issueScope, projectId, key: "12" };
    expect((yield* client["issues.list"]({ projectId, state: "open" })).entries[0]).toMatchObject({
      key: "12",
      title: "Fixture issue",
    });
    expect(
      yield* client["issues.summaries"]({ ...issueScope, projectId, keys: ["12"] }),
    ).toMatchObject([{ displayKey: "#12" }]);
    expect(yield* client["issues.templates"]({ ...issueScope, projectId })).toMatchObject({
      templates: [{ name: "Bug", labels: ["bug"] }],
      externalTemplates: [
        { name: "Form", url: "https://github.com/example/cadre/issues/new?template=form.yml" },
      ],
      blankIssuesEnabled: false,
    });
    const issue = yield* client["issues.detail"](issueRef);
    expect(issue.linkedPullRequests).toMatchObject([
      { number: 7, state: "merged", closesIssue: true },
      { number: 21, state: "open", closesIssue: true },
    ]);
    expect(issue.events).toMatchObject([
      { kind: "referenced", reference: { kind: "pull-request", number: 7 } },
    ]);
    expect(issue.reactions).toEqual([
      { content: "heart", count: 2, actors: ["other"], viewerHasReacted: true },
    ]);
    yield* client["issues.react"]({ ...issueRef, content: "heart", reacted: true });
    yield* client["issues.react"]({
      ...issueRef,
      content: "heart",
      subjectId: "9",
      reacted: false,
    });
    expect(
      yield* Effect.isFailure(
        client["issues.react"]({ ...issueRef, content: "heart", subjectId: "8", reacted: true }),
      ),
    ).toBe(true);
    expect(issue).toMatchObject({
      title: "Fixture issue",
      comments: [{ body: "Comment" }],
      viewer: "viewer",
    });
    expect((yield* client["issues.comments"]({ ...issueRef, cursor: "1" })).comments[0]?.id).toBe(
      "9",
    );
    expect(
      (yield* client["issues.candidates"]({ ...issueScope, projectId })).assignees[0]?.login,
    ).toBe("viewer");
    yield* dispatch({
      type: "thread.issue.link",
      threadId,
      commandId: CommandId.make("link-issue"),
      ...issueRef,
      title: issue.title,
      url: issue.url,
      displayKey: issue.displayKey,
      source: "manual",
    });
    expect((yield* thread()).thread.issues).toMatchObject([{ key: "12" }]);
    expect(yield* client["issues.linkedThreads"]({ ...issueScope, key: "12" })).toMatchObject({
      threads: [{ id: threadId }],
    });
    yield* dispatch({
      type: "thread.issue.unlink",
      threadId,
      commandId: CommandId.make("unlink-issue"),
      ...issueScope,
      key: "12",
    });
    expect((yield* client["issues.linkedThreads"]({ ...issueScope, key: "12" })).threads).toEqual(
      [],
    );
    const linearRef = {
      tracker: IssueTrackerKind.make("linear"),
      host: "linear.app",
      scope: "APP",
      key: "APP-42",
    };
    yield* dispatch({
      type: "thread.issue.link",
      threadId,
      projectId,
      commandId: CommandId.make("linear-link"),
      ...linearRef,
      title: "Example",
      url: "https://linear.app/team/issue/APP-42/example",
      displayKey: "APP-42",
      source: "manual",
    });
    expect((yield* client["issues.linkedThreads"](linearRef)).threads[0]?.id).toBe(threadId);
    yield* dispatch({
      type: "thread.issue.unlink",
      threadId,
      commandId: CommandId.make("linear-unlink"),
      ...linearRef,
    });
    expect((yield* client["issues.linkedThreads"](linearRef)).threads).toEqual([]);
    expect(
      yield* Effect.isFailure(
        client["issues.comment"]({ ...issueRef, body: "Do not send", audience: "internal" }),
      ),
    ).toBe(true);
    expect(
      yield* Effect.isFailure(
        client["issues.update"]({ ...issueRef, scope: "another/repo", body: "Do not send" }),
      ),
    ).toBe(true);
    expect(
      yield* client["issues.create"]({
        ...issueScope,
        projectId,
        title: "New",
        body: "",
        labels: [],
        assignees: [],
      }),
    ).toMatchObject({ key: "12" });
    yield* client["issues.comment"]({ ...issueRef, body: "Public comment" });
    yield* client["issues.update"]({ ...issueRef, labels: ["bug"] });
    yield* client["issues.setState"]({ ...issueRef, state: "Completed" });
    const issueWrites = NodeFS.readFileSync(NodePath.join(home, "issue-writes"), "utf8");
    expect(issueWrites).not.toContain("Do not send");
    expect(issueWrites).toContain("Public comment");
    expect(issueWrites).toContain('"state_reason":"completed"');
    NodeFS.writeFileSync(NodePath.join(cwd, "--literal"), "literal");
    const feature = yield* Stream.runCollect(
      runAction({
        cwd,
        actionId: "new-feature",
        action: "commit",
        featureBranch: true,
        filePaths: ["--literal"],
      }),
    );
    expect(feature.at(-1)).toMatchObject({
      kind: "action_finished",
      result: { branch: { status: "created" }, commit: { status: "created" } },
    });
    expect(git("show", "HEAD:--literal")).toBe("literal");
    expect(git("branch", "--show-current")).toMatch(/^cadre\//u);
    const untouched = git("rev-parse", "HEAD");
    const branch = git("branch", "--show-current");
    git("switch", "topic");
    git("push", "-q", NodePath.join(home, "remote.git"), untouched + ":refs/heads/topic");
    NodeFS.appendFileSync(file, "will be local\n");
    const refused = yield* Stream.runCollect(
      runAction({ cwd, action: "commit_push_pr", commitMessage: "Local", actionId: "non-forward" }),
    );
    expect(refused.at(-1)).toMatchObject({ kind: "action_failed", phase: "push" });
    expect(git("log", "-1", "--format=%s")).toBe("Local");
    expect(git("--git-dir=" + NodePath.join(home, "remote.git"), "rev-parse", "topic")).toBe(
      untouched,
    );
    expect(git("rev-parse", branch)).toBe(untouched);
    const atHead = git("rev-parse", "HEAD");
    NodeFS.writeFileSync(NodePath.join(home, "pr-head"), untouched);
    expect(yield* client["pullRequests.reviewGuide"](reference)).toEqual({
      guide: null,
      run: null,
      currentHeadSha: untouched,
    });
    expect(yield* Effect.isFailure(client["pullRequests.generateReviewGuide"](reference))).toBe(
      true,
    );
    const prepare = client["git.preparePullRequestThread"];
    const local = { cwd, reference: "#7", mode: "local" } as const;
    const marker = NodePath.join(cwd, "unfinished");
    NodeFS.writeFileSync(marker, "keep");
    expect(yield* Effect.isFailure(prepare(local))).toBe(true);
    const prCheckout = yield* prepare({ ...local, mode: "worktree" });
    const folder = prCheckout.worktreePath!;
    expect(git("-C", folder, "rev-parse", "HEAD")).toBe(untouched);
    expect(git("rev-parse", "HEAD")).toBe(atHead);
    expect(NodeFS.readFileSync(marker, "utf8")).toBe("keep");
    const reviewThread = {
      ...gitThread,
      branch: prCheckout.branch,
      worktreePath: folder,
      threadId: ThreadId.make("pr-thread"),
      commandId: CommandId.make("open-pr"),
    };
    expect(yield* Effect.isFailure(dispatch({ ...reviewThread, worktreePath: home }))).toBe(true);
    yield* dispatch(reviewThread);
    expect(yield* Effect.isFailure(client["vcs.removeWorktree"]({ cwd, path: folder }))).toBe(true);
    if (supportsPty) {
      const terminal = {
        threadId: reviewThread.threadId,
        terminalId: "review",
        cwd: folder,
        worktreePath: folder,
      };
      expect(
        yield* Effect.isFailure(client["terminal.open"]({ ...terminal, worktreePath: cwd })),
      ).toBe(true);
      expect(yield* client["terminal.open"](terminal)).toMatchObject({
        cwd: folder,
        worktreePath: folder,
      });
      yield* client["terminal.close"]({ threadId: terminal.threadId, deleteHistory: true });
    }
    NodeFS.unlinkSync(marker);
    expect(yield* prepare(local)).toMatchObject({ worktreePath: null, isOnPullRequestHead: true });
    expect(git("rev-parse", "HEAD")).toBe(untouched);
    git("switch", "topic");
    yield* verifyFiles(client, cwd, home, projectId, threadId, httpBaseUrl);
    const launch = client["orchestration.launchThread"];
    const requestWorktree = {
      threadId: ThreadId.make("wt-chat"),
      reuseExistingThread: true,
      commandId: CommandId.make("create-wt"),
      projectId,
      title: "Isolated",
      generateTitle: false,
      creationSource: "web",
      modelSelection: { instanceId: ProviderInstanceId.make("devReplay"), model: "multi-turn" },
      runtimeMode: "approval-required",
      interactionMode: "default",
      workspaceStrategy: { type: "worktree", baseRef: "main", branch: "cadre/created" },
    } as const;
    const setup = (threadId: ThreadId, includeProjectCheck = true) =>
      client
        .subscribeWorktreeSetup({ threadId, includeProjectCheck })
        .pipe(Stream.runHead, Effect.map(Option.getOrThrow));
    const draft = {
      ...gitThread,
      threadId: requestWorktree.threadId,
      commandId: CommandId.make("worktree-draft"),
      title: "Keep draft title",
      modelSelection: requestWorktree.modelSelection,
      toolOverrides: { mcpServers: { local: false } },
    };
    yield* dispatch(draft);
    expect(yield* setup(requestWorktree.threadId)).toBeNull();
    const before = git("worktree", "list", "--porcelain");
    expect(
      yield* Effect.isFailure(
        launch({
          ...requestWorktree,
          workspaceStrategy: { ...requestWorktree.workspaceStrategy, branch: "../x" },
        }),
      ),
    ).toBe(true);
    expect(git("worktree", "list", "--porcelain")).toBe(before);
    const failed = yield* setup(requestWorktree.threadId);
    expect(failed?.phase).toBe("failed");
    const isolated = yield* launch(requestWorktree);
    expect(isolated.projection.thread).toMatchObject({
      id: draft.threadId,
      title: draft.title,
      toolOverrides: draft.toolOverrides,
    });
    const created = isolated.projection.thread.worktreePath!;
    const completed = yield* setup(requestWorktree.threadId);
    expect(completed).toMatchObject({
      phase: "done",
      branch: "cadre/created",
      baseRef: "main",
      worktreePath: created,
    });
    expect(completed?.sequence).toBeGreaterThan(failed!.sequence);
    expect(completed?.attemptId).not.toBe(failed!.attemptId);
    expect(completed?.stages.map((s) => s.status)).toEqual([
      "done",
      "skipped",
      "done",
      "skipped",
      "skipped",
      "done",
    ]);
    expect((yield* setup(requestWorktree.threadId, false))?.stages[0]?.id).toBe("fetch");
    expect(yield* client["worktreeSetup.cancel"]({ threadId: requestWorktree.threadId })).toEqual({
      cancelled: false,
    });
    expect(git("-C", created, "rev-parse", "HEAD")).toBe(git("rev-parse", "main"));
    expect(git("-C", created, "branch", "--show-current")).toBe("cadre/created");
    expect(git("rev-parse", "HEAD")).toBe(atHead);
    const after = git("worktree", "list", "--porcelain");
    expect((yield* launch(requestWorktree)).projection.thread.worktreePath).toBe(created);
    expect(
      yield* Effect.isFailure(
        launch({
          ...requestWorktree,
          workspaceStrategy: { ...requestWorktree.workspaceStrategy, branch: "cadre/duplicate" },
        }),
      ),
    ).toBe(true);
    expect(git("worktree", "list", "--porcelain")).toBe(after);
    expect((yield* setup(requestWorktree.threadId))?.attemptId).toEqual(completed?.attemptId);
    const getFolder = client["workspace.taskFolder"];
    expect((yield* getFolder({ worktreePath: created })).taskFolder).toBeNull();
    const siblings = ["api", "ui"].map((name) => {
      const path = NodePath.join(home, name);
      git("clone", "--quiet", "--no-local", "--branch", "main", "--", cwd, path);
      return { name, path };
    });
    yield* client["projects.mutate"]({
      type: "project.update",
      projectId,
      commandId: CommandId.make("track-siblings"),
      trackFolders: siblings,
    });
    const multi = {
      ...requestWorktree,
      threadId: ThreadId.make("worktree-group"),
      reuseExistingThread: false,
      commandId: CommandId.make("group"),
      workspaceStrategy: {
        ...requestWorktree.workspaceStrategy,
        branch: "cadre/group",
        repositories: [{ path: siblings[0]!.path }],
      },
    };
    expect(
      yield* Effect.isFailure(
        launch({
          ...multi,
          workspaceStrategy: { ...multi.workspaceStrategy, repositories: [{ path: home }] },
        }),
      ),
    ).toBe(true);
    const legacyLayout = NodePath.join(cwd, "t3.json");
    NodeFS.writeFileSync(legacyLayout, JSON.stringify({ worktreeLayout: { create: "exit 99" } }));
    expect((yield* client["workspace.layoutCommands"]({ projectId })).commands).toEqual([]);
    const layout = NodePath.join(cwd, "cadre.json");
    const markerFile = NodePath.join(home, "layout-marker");
    NodeFS.writeFileSync(
      layout,
      JSON.stringify({ worktreeLayout: { create: "touch " + markerFile } }),
    );
    expect((yield* client["workspace.layoutCommands"]({ projectId })).commands).toEqual([
      { kind: "create", command: "touch " + markerFile, approved: false },
    ]);
    NodeFS.unlinkSync(legacyLayout);
    expect(yield* Effect.isFailure(launch(multi))).toBe(true);
    expect(NodeFS.existsSync(markerFile)).toBe(false);
    expect(git("worktree", "list", "--porcelain")).toBe(after);
    const approve = (command: string | null) =>
      client["workspace.approveLayoutCommands"]({
        projectId,
        approvals: [{ kind: "create", command }],
      });
    const create =
      'git worktree add -b "$T3_WORKTREE_BRANCH" -- "$T3_WORKTREE_PROJECT_PATH" "$T3_WORKTREE_BASE"';
    expect(yield* Effect.isFailure(approve(create))).toBe(true);
    NodeFS.writeFileSync(layout, JSON.stringify({ worktreeLayout: { create } }));
    expect((yield* approve(create)).commands[0]?.approved).toBe(true);
    NodeFS.writeFileSync(
      layout,
      JSON.stringify({ worktreeLayout: { create: "touch " + markerFile } }),
    );
    expect((yield* client["workspace.layoutCommands"]({ projectId })).commands[0]?.approved).toBe(
      false,
    );
    expect(yield* Effect.isFailure(launch(multi))).toBe(true);
    expect(NodeFS.existsSync(markerFile)).toBe(false);
    NodeFS.writeFileSync(layout, JSON.stringify({ worktreeLayout: { create } }));
    const custom = yield* launch({
      ...multi,
      threadId: ThreadId.make("custom-thread"),
      commandId: CommandId.make("custom-create"),
      workspaceStrategy: {
        ...requestWorktree.workspaceStrategy,
        branch: "cadre/custom",
        repositories: [],
      },
    });
    const customPath = custom.projection.thread.worktreePath!;
    expect(git("-C", customPath, "branch", "--show-current")).toBe("cadre/custom");
    expect((yield* getFolder({ worktreePath: customPath })).taskFolder?.projectPath).toBe(
      customPath,
    );
    const removeThread = {
      type: "thread.delete",
      threadId: custom.projection.thread.id,
      commandId: CommandId.make("delete-empty-task"),
      onlyIfUnused: true,
    } as const;
    const deleted = yield* dispatch(removeThread);
    expect(yield* dispatch(removeThread)).toEqual(deleted);
    expect(
      yield* Effect.isFailure(
        client["orchestration.getThreadProjection"]({ threadId: removeThread.threadId }),
      ),
    ).toBe(true);
    expect(NodeFS.existsSync(customPath)).toBe(true);
    const cleanupReport = yield* client["server.runStorageCleanup"]({});
    expect(cleanupReport.entries).toContainEqual(
      expect.objectContaining({ path: customPath, outcome: "kept" }),
    );
    expect(
      Option.getOrThrow(yield* Stream.runHead(client["server.getStorageCleanupReport"]({}))),
    ).toEqual(cleanupReport);
    const onRemove = 'git worktree remove -- "$T3_WORKTREE_PROJECT_PATH"';
    NodeFS.writeFileSync(layout, JSON.stringify({ worktreeLayout: { create, remove: onRemove } }));
    const removeCustom = () => client["vcs.removeWorktree"]({ cwd, path: customPath });
    expect(yield* Effect.isFailure(removeCustom())).toBe(true);
    yield* client["workspace.approveLayoutCommands"]({
      projectId,
      approvals: [{ kind: "remove", command: onRemove }],
    });
    const untrackedFile = NodePath.join(customPath, "untracked");
    NodeFS.writeFileSync(untrackedFile, "keep");
    expect(yield* Effect.isFailure(removeCustom())).toBe(true);
    expect(NodeFS.readFileSync(untrackedFile, "utf8")).toBe("keep");
    NodeFS.unlinkSync(untrackedFile);
    yield* removeCustom();
    expect(NodeFS.existsSync(customPath)).toBe(false);
    expect(git("show-ref", "--verify", "refs/heads/cadre/custom")).toContain("cadre/custom");
    expect((yield* approve(null)).commands[0]?.approved).toBe(false);
    NodeFS.unlinkSync(layout);
    const unused = yield* launch({
      ...multi,
      threadId: ThreadId.make("unused-thread"),
      commandId: CommandId.make("unused-create"),
      workspaceStrategy: {
        ...requestWorktree.workspaceStrategy,
        branch: "cadre/unused",
        repositories: [],
      },
    });
    const unusedPath = unused.projection.thread.worktreePath!;
    yield* dispatch({
      ...removeThread,
      threadId: unused.projection.thread.id,
      commandId: CommandId.make("unused-delete"),
    });
    const cleanupOnDelete = (worktreeOnDelete: boolean) =>
      client["server.updateSettings"]({ patch: { storageCleanup: { worktreeOnDelete } } });
    yield* cleanupOnDelete(true);
    expect((yield* client["server.runStorageCleanup"]({})).entries).toContainEqual(
      expect.objectContaining({ path: unusedPath, outcome: "removed" }),
    );
    expect(NodeFS.existsSync(unusedPath)).toBe(false);
    expect(git("show-ref", "--verify", "refs/heads/cadre/unused")).toContain("cadre/unused");
    yield* cleanupOnDelete(false);
    const group = yield* launch(multi);
    const primary = group.projection.thread.worktreePath!;
    expect(yield* setup(multi.threadId)).toMatchObject({ phase: "done", worktreePath: primary });
    const task = (yield* getFolder({ worktreePath: NodePath.join(primary, filename) })).taskFolder!;
    expect(task).toMatchObject({
      projectId,
      projectRoot: NodeFS.realpathSync(cwd),
      projectPath: primary,
      projectIsWorktree: true,
      baseBranch: "main",
    });
    expect(task.repositories).toEqual([
      {
        repositoryPath: NodeFS.realpathSync(siblings[0]!.path),
        worktreePath: NodePath.join(task.root, "api"),
        name: "api",
      },
    ]);
    const add = client["workspace.addTaskFolderRepository"];
    const extra = { threadId: multi.threadId, repositoryPath: siblings[1]!.path };
    const expanded = yield* add(extra);
    expect(yield* add(extra)).toEqual(expanded);
    expect(expanded.repositories).toHaveLength(2);
    for (const checkout of [primary, ...expanded.repositories.map((item) => item.worktreePath)]) {
      expect(git("-C", checkout, "branch", "--show-current")).toBe("cadre/group");
      expect((yield* getFolder({ worktreePath: checkout })).taskFolder).toEqual(expanded);
      expect((yield* client["vcs.listRefs"]({ cwd: checkout })).isRepo).toBe(true);
    }
    expect(yield* Effect.isFailure(add({ ...extra, repositoryPath: home }))).toBe(true);
    expect(yield* Effect.isFailure(client["vcs.removeWorktree"]({ cwd, path: primary }))).toBe(
      true,
    );
    expect(git("branch", "--show-current")).toBe("topic");

    git("push", "-q", NodePath.join(home, "remote.git"), "HEAD:refs/heads/main");
    const request = {
      provider: SourceControlProviderKind.make("github"),
      repository: "example/cadre",
    };
    const repo = yield* client["sourceControl.lookupRepository"](request);
    expect(repo.nameWithOwner).toBe(request.repository);
    const destinationPath = NodePath.join(home, "clone");
    const clone = { remoteUrl: repo.url, destinationPath };
    yield* client["sourceControl.cloneRepository"](clone);
    expect(NodeFS.existsSync(NodePath.join(destinationPath, ".git"))).toBe(true);
    expect(yield* Effect.isFailure(client["sourceControl.cloneRepository"](clone))).toBe(true);
    expect(
      yield* Effect.isFailure(
        client["sourceControl.cloneRepository"]({
          ...clone,
          destinationPath: NodePath.join(home, "..", "escapes"),
        }),
      ),
    ).toBe(true);
    const cloneId = ProjectId.make("clone-project");
    const checkout = NodePath.join(home, "new-checkout");
    const start = yield* client["projectClone.start"]({
      ...request,
      projectId: cloneId,
      title: "Cloned",
      createdAt: DateTime.formatIso(yield* DateTime.now),
      destinationPath: checkout,
    });
    expect(start.projectId).toBe(cloneId);
    const phase = (projectId: ProjectId) =>
      client.subscribeProjectClones({}).pipe(
        Stream.flatMap((jobs) => Stream.fromIterable(jobs)),
        Stream.filter((job) => job.projectId === projectId && job.phase !== "running"),
        Stream.runHead,
        Effect.map(Option.getOrThrow),
      );
    expect(yield* phase(cloneId)).toMatchObject({
      phase: "done",
      percent: 100,
    });
    expect(NodeFS.existsSync(NodePath.join(checkout, ".git"))).toBe(true);
    expect(yield* client["projectClone.cancel"]({ projectId: cloneId })).toEqual({
      applied: false,
    });
    expect(yield* client["projectClone.retry"]({ projectId: cloneId })).toEqual({ applied: false });
    for (const kind of ["retry", "cancel"]) {
      const projectId = ProjectId.make("clone-" + kind);
      const destinationPath = NodePath.join(home, kind);
      yield* client["projectClone.start"]({
        ...request,
        projectId,
        title: kind,
        destinationPath,
        repository: "example/" + kind,
        createdAt: DateTime.formatIso(yield* DateTime.now),
      });
      if (kind === "cancel")
        expect(yield* client["projectClone.cancel"]({ projectId })).toEqual({ applied: true });
      expect((yield* phase(projectId)).phase).toBe(kind === "cancel" ? "cancelled" : "failed");
      expect(NodeFS.existsSync(destinationPath)).toBe(false);
      if (kind === "retry") {
        expect(yield* client["projectClone.retry"]({ projectId })).toEqual({ applied: true });
        expect((yield* phase(projectId)).phase).toBe("done");
      }
    }
  });
}

function verifyFiles(
  client: WsRpcProtocolClient,
  cwd: string,
  home: string,
  projectId: ProjectId,
  threadId: ThreadId,
  httpBaseUrl: string,
) {
  return Effect.gen(function* () {
    const canonical = NodeFS.realpathSync(cwd);
    const relativePath = "docs/한글.md";
    const target = { cwd, relativePath };
    const contents = "🌿 한글 Cadre and cadre\n둘째 줄\n";
    const write = client["projects.writeFile"];
    const read = client["projects.readFile"];
    expect((yield* read({ ...target, allowMissing: true })).exists).toBe(false);
    expect(
      yield* Effect.isFailure(
        write({ ...target, contents, ifRevisions: [fileContentRevision("")] }),
      ),
    ).toBe(true);
    yield* write({ ...target, contents });
    expect(yield* read(target)).toMatchObject({
      contents,
      truncated: false,
      byteLength: new TextEncoder().encode(contents).length,
    });
    const revision = fileContentRevision(contents);
    const next = "saved";
    const file = NodePath.join(cwd, relativePath);
    const mint = (path: string) =>
      client["assets.createUrl"]({ resource: { _tag: "draft-workspace-file", cwd, path } });
    const asset = yield* mint(relativePath);
    const http = yield* HttpClient.HttpClient;
    const url = httpBaseUrl + asset.relativeUrl;
    expect(yield* (yield* http.get(url)).text).toBe(contents);
    NodeFS.writeFileSync(NodePath.join(cwd, ".gitignore"), "tmp.log\n");
    NodeFS.writeFileSync(NodePath.join(cwd, "tmp.log"), "Cadre");
    expect(
      (yield* client["projects.listEntries"]({ cwd, directoryPath: "docs" })).entries,
    ).toMatchObject([{ path: relativePath, kind: "file" }]);
    expect((yield* client["projects.listIgnoredFiles"]({ cwd })).files).toMatchObject([
      { path: "tmp.log", byteLength: 5 },
    ]);
    expect(
      (yield* client["projects.searchEntries"]({ cwd, query: ".md", limit: 10 })).entries,
    ).toMatchObject([{ path: relativePath }]);
    const search = client["projects.searchContents"];
    const query = {
      cwd,
      query: "cadre",
      limit: 20,
      useRegex: false,
      wholeWord: true,
      caseSensitive: false,
    };
    expect((yield* search(query)).matches).toMatchObject([
      {
        path: relativePath,
        lineNumber: 1,
        matchRanges: [
          { start: 6, end: 11 },
          { start: 16, end: 21 },
        ],
      },
    ]);
    expect(
      (yield* search({ ...query, useRegex: true, query: "[" })).regexFallbackError,
    ).toBeDefined();
    const filepath = NodePath.join(canonical, relativePath);
    const open = client["shell.openInEditor"];
    expect((yield* client["server.getConfig"]({})).availableEditors).toEqual(["vscode"]);
    yield* open({
      cwd: filepath,
      editor: "vscode",
      projectRoot: cwd,
      position: { line: 2, column: 3 },
    });
    expect(NodeFS.readFileSync(NodePath.join(home, "editor-target"), "utf8").trim()).toBe(
      "--goto\n" + filepath + ":2:3",
    );
    expect(yield* Effect.isFailure(open({ cwd: home, editor: "vscode", projectRoot: cwd }))).toBe(
      true,
    );
    expect(yield* Effect.isFailure(open({ cwd: canonical, editor: "cursor" }))).toBe(true);
    expect(
      (yield* client["filesystem.getMetadata"]({ paths: [filepath, canonical] })).entries,
    ).toMatchObject([{ kind: "file" }, { kind: "directory" }]);
    expect(
      (yield* client["filesystem.browse"]({ partialPath: NodePath.join(cwd, "do") })).entries,
    ).toMatchObject([{ name: "docs" }]);
    expect((yield* client["workspace.scanFolders"]({ workspaceRoot: cwd })).isGitRepository).toBe(
      true,
    );
    expect((yield* client["workspace.listFolders"]({ projectId })).folders).toEqual([]);
    yield* write({ ...target, contents: next, ifRevisions: [revision] });
    yield* write({ ...target, contents: next, ifRevisions: [revision] });
    expect(NodeFS.readFileSync(file, "utf8")).toBe(next);
    expect((yield* http.get(url)).status).toBe(404);
    NodeFS.writeFileSync(file, "edited elsewhere");
    const conflict = yield* Effect.flip(
      write({ ...target, contents: next, ifRevisions: [revision] }),
    );
    expect(conflict).toMatchObject({ _tag: "ProjectWriteFileError", failure: "changed_on_disk" });
    expect(NodeFS.readFileSync(file, "utf8")).toBe("edited elsewhere");
    const large = "한".repeat(128 * 1024);
    NodeFS.writeFileSync(file, "\ufeffedited elsewhere");
    yield* write({
      ...target,
      contents: large,
      ifRevisions: [fileContentRevision("edited elsewhere")],
    });
    expect((yield* read(target)).contents).toBe(large);
    expect(
      yield* Effect.isFailure(write({ ...target, contents: "x".repeat(1024 * 1024 + 1) })),
    ).toBe(true);
    expect(NodeFS.readFileSync(file, "utf8")).toBe("\ufeff" + large);
    const outside = NodePath.join(home, "outside");
    NodeFS.writeFileSync(outside, "keep");
    const report = NodePath.join(home, "검증 결과.md");
    NodeFS.writeFileSync(report, contents);
    const external = { cwd, relativePath: report };
    expect(yield* read(external)).toMatchObject({ contents, relativePath: report, readOnly: true });
    expect(yield* Effect.isFailure(write({ ...external, contents: "unsafe" }))).toBe(true);
    expect(yield* (yield* http.get(httpBaseUrl + (yield* mint(report)).relativeUrl)).text).toBe(
      contents,
    );
    const media = (path: string) =>
      client["assets.createUrl"]({ resource: { _tag: "media-file", threadId, path } });
    const pdfPath = NodePath.join(home, "문서.pdf");
    NodeFS.writeFileSync(pdfPath, "%PDF-1.7");
    const pdf = yield* http.get(httpBaseUrl + (yield* media(pdfPath)).relativeUrl);
    expect(pdf.headers["content-type"]).toBe("application/pdf");
    expect(pdf.headers["content-disposition"]).toBe("inline");
    const wavPath = NodePath.join(home, "short.wav");
    NodeFS.writeFileSync(wavPath, "RIFF0000WAVE");
    const wav = httpBaseUrl + (yield* media(wavPath)).relativeUrl;
    const part = yield* http.get(wav, { headers: { range: "bytes=8-" } });
    expect(part.status).toBe(206);
    expect(part.headers["content-type"]).toBe("audio/wav");
    expect(part.headers["content-range"]).toBe("bytes 8-11/12");
    expect(yield* part.text).toBe("WAVE");
    const preview = NodePath.join(cwd, "시안");
    NodeFS.mkdirSync(NodePath.join(preview, "static"), { recursive: true });
    const page = NodePath.join(preview, "index.html");
    const html = '<link rel="stylesheet" href="static/site.css"><h1>Preview</h1>';
    NodeFS.writeFileSync(page, html);
    NodeFS.writeFileSync(NodePath.join(preview, "static", "site.css"), "h1{color:blue}");
    NodeFS.writeFileSync(NodePath.join(preview, ".private.css"), "private");
    NodeFS.symlinkSync(page, NodePath.join(preview, "linked.html"));
    const pageUrl = new URL((yield* media(page)).relativeUrl, httpBaseUrl);
    const rendered = yield* http.get(pageUrl.href);
    expect(rendered.headers["content-type"]).toMatch(/^text\/html/);
    expect(rendered.headers["content-disposition"]).toBe("inline");
    expect(rendered.headers["content-security-policy"]).toContain("sandbox allow-scripts");
    expect(rendered.headers["content-security-policy"]).not.toContain("allow-same-origin");
    expect(yield* rendered.text).toBe(html);
    const sheet = new URL("static/site.css", pageUrl).href;
    const opaque = { headers: { origin: "null" } };
    expect((yield* http.get(pageUrl.href, opaque)).status).toBe(403);
    const style = yield* http.get(sheet, opaque);
    expect(style.headers["access-control-allow-origin"]).toBe("null");
    expect(style.headers["content-type"]).toMatch(/^text\/css/);
    expect(yield* style.text).toBe("h1{color:blue}");
    for (const path of [".private.css", "linked.html"]) {
      expect((yield* http.get(new URL(path, pageUrl).href)).status).toBe(404);
    }
    const download = yield* client["assets.createUrl"]({
      resource: { _tag: "media-file", threadId, path: page, disposition: "attachment" },
    });
    const downloadUrl = new URL(download.relativeUrl, httpBaseUrl);
    const saved = yield* http.get(downloadUrl.href);
    expect(saved.headers["content-disposition"]).toContain("attachment");
    expect(yield* saved.text).toBe(html);
    expect((yield* http.get(new URL("static/site.css", downloadUrl).href)).status).toBe(404);
    const externalPage = NodePath.join(home, "시안.HTM");
    NodeFS.renameSync(page, externalPage);
    expect((yield* http.get(sheet)).status).toBe(404);
    const externalUrl = new URL((yield* media(externalPage)).relativeUrl, httpBaseUrl);
    expect((yield* http.get(externalUrl.href)).headers["content-type"]).toMatch(/^text\/html/);
    NodeFS.writeFileSync(NodePath.join(home, "other.js"), "private");
    expect((yield* http.get(new URL("other.js", externalUrl).href)).status).toBe(404);
    const png = NodePath.join(home, "다른 프로젝트.png");
    NodeFS.writeFileSync(png, pixelPng.dataUrl.slice(pixelPng.dataUrl.indexOf(",") + 1), "base64");
    const mediaUrl = httpBaseUrl + (yield* media(png)).relativeUrl;
    const picture = yield* http.get(mediaUrl);
    expect(picture.headers["content-type"]).toBe("image/png");
    expect((yield* picture.arrayBuffer).byteLength).toBe(pixelPng.sizeBytes);
    NodeFS.renameSync(report, png);
    expect((yield* http.get(mediaUrl)).status).toBe(404);
    const privateFile = NodePath.join(home, ".cadre", "data", "internal.txt");
    NodeFS.writeFileSync(privateFile, "private");
    expect(yield* Effect.isFailure(read({ cwd, relativePath: privateFile }))).toBe(true);
    expect(yield* Effect.isFailure(media(privateFile))).toBe(true);
    expect(yield* Effect.isFailure(mint(privateFile))).toBe(true);
    expect(
      yield* Effect.isFailure(
        client["assets.createUrl"]({
          resource: { _tag: "workspace-file", threadId, path: png },
        }),
      ),
    ).toBe(true);
    NodeFS.symlinkSync(home, NodePath.join(cwd, "outside-dir"));
    NodeFS.symlinkSync(outside, NodePath.join(cwd, "link"));
    for (const path of ["../outside", "outside-dir/outside", "link", ".git/config"]) {
      expect(yield* Effect.isFailure(mint(path))).toBe(true);
      expect(yield* Effect.isFailure(read({ cwd, relativePath: path }))).toBe(true);
      expect(yield* Effect.isFailure(write({ cwd, relativePath: path, contents: "unsafe" }))).toBe(
        true,
      );
    }
    expect(NodeFS.readFileSync(outside, "utf8")).toBe("keep");
    const icon = () =>
      client["assets.createUrl"]({ resource: { _tag: "project-favicon", cwd, path: "other.svg" } });
    const setIcon = (faviconPath: string | null) =>
      client["projects.mutate"]({
        type: "project.update",
        commandId: CommandId.make(faviconPath ? "choose-icon" : "reset-icon"),
        projectId,
        projectIcon: null,
        faviconPath,
      });
    const config = NodePath.join(cwd, "cadre.json");
    const image = NodePath.join(cwd, "selected.svg");
    const svg = '<svg xmlns="http://www.w3.org/2000/svg"><circle r="4"/></svg>';
    NodeFS.writeFileSync(config, JSON.stringify({ iconPath: "brand.svg" }));
    NodeFS.writeFileSync(NodePath.join(cwd, "brand.svg"), svg);
    NodeFS.writeFileSync(image, svg.replace("4", "8"));
    yield* setIcon("selected.svg");
    const selected = httpBaseUrl + (yield* icon()).relativeUrl;
    const response = yield* http.get(selected);
    expect(response.headers["content-type"]).toBe("image/svg+xml");
    expect(response.headers["content-security-policy"]).toContain("sandbox");
    expect(yield* response.text).toBe(svg.replace("4", "8"));
    NodeFS.writeFileSync(image, svg + "\n");
    expect((yield* http.get(selected)).status).toBe(404);
    yield* setIcon(null);
    expect(yield* (yield* http.get(httpBaseUrl + (yield* icon()).relativeUrl)).text).toBe(svg);
    NodeFS.unlinkSync(image);
    NodeFS.symlinkSync(outside, image);
    NodeFS.writeFileSync(config, JSON.stringify({ iconPath: "selected.svg" }));
    expect((yield* icon()).relativeUrl).toMatch(/\/project-favicon-missing$/);
    for (const entry of [image, config, NodePath.join(cwd, "brand.svg")]) NodeFS.unlinkSync(entry);
  });
}

function verifyTerminal(client: WsRpcProtocolClient, cwd: string) {
  return Effect.gen(function* () {
    const threadId = ThreadId.make("chat-multi-turn");
    const key = { threadId, terminalId: "shell-a" };
    const other = { threadId, terminalId: "shell-b" };
    expect(
      yield* Effect.isFailure(client["terminal.open"]({ ...key, cwd: NodePath.dirname(cwd) })),
    ).toBe(true);
    expect(yield* Effect.isFailure(Stream.runHead(client["terminal.observe"](key)))).toBe(true);
    const first = yield* client["terminal.open"]({ ...key, cwd, cols: 80, rows: 24 });
    const second = yield* client["terminal.open"]({ ...other, cwd });
    expect(first.pid).toBeGreaterThan(0);
    expect(second.pid).not.toBe(first.pid);
    const metadata = () =>
      Stream.runHead(client.subscribeTerminalMetadata({})).pipe(Effect.map(Option.getOrThrow));
    const sessions = yield* metadata();
    expect(sessions.type === "snapshot" && sessions.terminals.map((t) => t.terminalId)).toEqual([
      "shell-a",
      "shell-b",
    ]);
    expect(
      yield* Effect.isFailure(
        client["terminal.write"]({ ...key, expectedPid: second.pid!, data: "exit\r" }),
      ),
    ).toBe(true);
    const activity = yield* client["terminal.attach"](key).pipe(
      Stream.tap((item) =>
        Effect.gen(function* () {
          if (item.type !== "snapshot") return;
          expect(item.snapshot.pid).toBe(first.pid);
          yield* client["terminal.resize"]({ ...key, cols: 98, rows: 37 });
          const write = client["terminal.write"];
          yield* write({ ...key, plainWrite: "start", data: "exit 9\r" });
          yield* write({ ...key, plainWrite: "abort", data: "" });
          yield* write({ ...key, plainWrite: "start", data: "test -t 0 && " });
          yield* write({
            ...key,
            expectedPid: first.pid!,
            plainWrite: "end",
            data: "test -t 1 && printf 'cadre-%s\\n' '한글' && stty size; exit 7\r",
          });
        }),
      ),
      Stream.takeUntil((item) => item.type === "exited"),
      Stream.runCollect,
    );
    const output = activity.map((item) => (item.type === "output" ? item.data : "")).join("");
    expect(output).toContain("cadre-한글");
    expect(output).toContain("37 98");
    expect(activity.at(-1)).toMatchObject({ type: "exited", exitCode: 7 });
    const observe = (maxHistoryBytes?: number) =>
      Stream.runHead(
        client["terminal.observe"]({
          ...key,
          ...(maxHistoryBytes === undefined ? {} : { maxHistoryBytes }),
          afterSequence: first.sequence!,
          sessionGeneration: first.sessionGeneration!,
        }),
      ).pipe(Effect.map(Option.getOrThrow));
    const replay = yield* observe();
    if (replay.type !== "snapshot") throw new Error("Missing terminal snapshot");
    expect(replay.snapshot).toMatchObject({
      status: "exited",
      incremental: true,
      exitCode: 7,
      cols: 98,
      rows: 37,
    });
    expect(replay.snapshot.history).toContain("cadre-한글");
    expect(yield* observe(0)).toMatchObject({ snapshot: { history: "", incremental: false } });
    expect(yield* Effect.isFailure(client["terminal.write"]({ ...key, data: "exit\r" }))).toBe(
      true,
    );
    yield* client["terminal.clear"](key);
    expect(yield* observe()).toMatchObject({ snapshot: { history: "", incremental: false } });
    const closed = yield* client["terminal.attach"]({
      ...key,
      cwd,
      restartIfNotRunning: true,
    }).pipe(
      Stream.tap((event) =>
        Effect.gen(function* () {
          if (event.type !== "snapshot") return;
          expect(event.snapshot.status).toBe("running");
          expect(event.snapshot.sessionGeneration).not.toBe(first.sessionGeneration);
          yield* client["terminal.close"]({ ...key, deleteHistory: true });
        }),
      ),
      Stream.runCollect,
    );
    expect(closed.at(-1)?.type).toBe("closed");
    expect(
      yield* Effect.isFailure(
        Stream.runHead(client["terminal.attach"]({ ...key, cwd, resume: true })),
      ),
    ).toBe(true);
    expect(yield* metadata()).toMatchObject({
      terminals: [{ terminalId: other.terminalId, pid: second.pid }],
    });
    const changes = yield* client.subscribeTerminalMetadata({}).pipe(
      Stream.tap((event) =>
        Effect.gen(function* () {
          if (event.type === "snapshot")
            yield* client["terminal.close"]({ threadId, deleteHistory: true });
        }),
      ),
      Stream.takeUntil((event) => event.type === "remove"),
      Stream.runCollect,
    );
    expect(changes.at(-1)).toMatchObject({ ...other, type: "remove" });
    expect(yield* metadata()).toMatchObject({ terminals: [] });
  });
}

const decodeProofKey = Schema.decodeUnknownEffect(DpopPublicJwk);

function verifyAccess(
  client: WsRpcProtocolClient,
  httpBaseUrl: string,
  bearerToken: string,
  discover: boolean,
) {
  return Effect.gen(function* () {
    const auth = yield* makeEnvironmentHttpApiGroupClient(httpBaseUrl, "auth");
    const headers = { authorization: "Bearer " + bearerToken };
    const pair = auth.pairingCredential({
      headers,
      payload: { label: "읽기 전용", scopes: ["orchestration:read"] },
    });
    const events = yield* client.subscribeAuthAccess({}).pipe(
      Stream.tap((event) => (event.type === "snapshot" ? pair : Effect.void)),
      Stream.take(2),
      Stream.runCollect,
    );
    const first = events[0];
    const second = events[1];
    if (first?.type !== "snapshot" || second?.type !== "pairingLinkUpserted")
      throw new Error("Missing access updates");
    expect(first.payload.clientSessions).toHaveLength(discover ? 3 : 1);
    const current = first.payload.clientSessions.find((item) => item.current)!;
    expect(current.connected).toBe(true);
    expect(
      yield* Effect.isFailure(
        auth.revokeClient({ headers, payload: { sessionId: current.sessionId } }),
      ),
    ).toBe(true);
    expect(yield* auth.revokePairingLink({ headers, payload: { id: second.payload.id } })).toEqual({
      revoked: true,
    });
    const { credential } = yield* pair;
    expect(
      yield* Effect.isFailure(
        bootstrapRemoteBearerSession({
          httpBaseUrl,
          credential,
          scopes: ["orchestration:read", "orchestration:operate"],
        }),
      ),
    ).toBe(true);
    const granted = yield* bootstrapRemoteBearerSession({
      httpBaseUrl,
      credential,
      scopes: AuthStandardClientScopes,
    });
    expect(granted.scope).toBe("orchestration:read");
    expect(yield* Effect.isFailure(bootstrapRemoteBearerSession({ httpBaseUrl, credential }))).toBe(
      true,
    );
    const other = { authorization: "Bearer " + granted.access_token };
    expect(yield* Effect.isFailure(auth.pairingCredential({ headers: other, payload: {} }))).toBe(
      true,
    );
    const snapshot = Option.getOrThrow(yield* Stream.runHead(client.subscribeAuthAccess({})));
    if (snapshot.type !== "snapshot") throw new Error("Missing access snapshot");
    const read = snapshot.payload.clientSessions.find((item) => item.scopes.length === 1)!;
    expect(yield* auth.revokeClient({ headers, payload: { sessionId: read.sessionId } })).toEqual({
      revoked: true,
    });
    expect(yield* auth.revokeOtherClients({ headers })).toEqual({ revokedCount: discover ? 2 : 0 });
    const keys = NodeCrypto.generateKeyPairSync("ec", { namedCurve: "prime256v1" });
    const key: DpopProofKey = {
      publicJwk: yield* decodeProofKey(keys.publicKey.export({ format: "jwk" })),
      sign: (input) =>
        Effect.sync(() =>
          NodeCrypto.sign("sha256", input, {
            key: keys.privateKey,
            dsaEncoding: "ieee-p1363",
          }),
        ),
    };
    const sign = (input: { method: string; url: string; accessToken?: string }) =>
      createProof({ ...input, key }).pipe(
        Effect.provide(Layer.merge(Digest.layerWebCrypto, SecureRandom.layerWebCrypto)),
      );
    const tokenProof = sign({ method: "POST", url: httpBaseUrl + "/oauth/token" });
    const signed = yield* exchangeRemoteDpopAccessToken({
      httpBaseUrl,
      credential: (yield* pair).credential,
      clientMetadata: { deviceType: "mobile", label: "Cadre Test", os: "iOS" },
      dpopProof: yield* tokenProof,
    });
    expect(signed.token_type).toBe("DPoP");
    expect(signed.scope).toBe("orchestration:read");
    const renewal = {
      httpBaseUrl,
      credential: signed.access_token,
      credentialType: AuthAccessTokenType,
      dpopProof: yield* tokenProof,
    } as const;
    const refreshed = yield* exchangeRemoteDpopAccessToken(renewal);
    expect(refreshed.access_token).not.toBe(signed.access_token);
    expect(yield* Effect.isFailure(exchangeRemoteDpopAccessToken(renewal))).toBe(true);
    const accessToken = refreshed.access_token;
    const proof = yield* sign({
      method: "GET",
      url: httpBaseUrl + "/api/auth/session",
      accessToken,
    });
    const session = auth.session({
      headers: { authorization: "DPoP " + accessToken, dpop: proof },
    });
    const authenticated = yield* session;
    expect(authenticated.sessionMethod).toBe("dpop-access-token");
    const clients = Option.getOrThrow(yield* Stream.runHead(client.subscribeAuthAccess({})));
    if (clients.type !== "snapshot") throw new Error("Missing paired device");
    expect(
      clients.payload.clientSessions.find((s) => s.sessionId === authenticated.sessionId),
    ).toMatchObject({
      method: "dpop-access-token",
      client: { deviceType: "mobile", label: "Cadre Test", os: "iOS" },
      scopes: ["orchestration:read"],
    });
    expect(yield* Effect.isFailure(session)).toBe(true);
    expect(
      (yield* auth.session({ headers: { authorization: "Bearer " + accessToken } })).authenticated,
    ).toBe(false);
    const socketUrl = new URL(
      appendOrchestrationProtocol(
        yield* resolveRemoteDpopWebSocketConnectionUrl({
          httpBaseUrl,
          wsBaseUrl: httpBaseUrl.replace("http:", "ws:"),
          accessToken,
          createProof: sign,
        }),
      ),
    );
    const open = (url: URL) =>
      Effect.promise(
        () =>
          new Promise<boolean>((resolve) => {
            const socket = new WebSocket(url);
            socket.onopen = () => {
              socket.close();
              resolve(true);
            };
            socket.onerror = () => resolve(false);
          }),
      );
    const unsigned = new URL(socketUrl);
    unsigned.searchParams.delete("dpop");
    expect(yield* open(unsigned)).toBe(false);
    expect(yield* open(socketUrl)).toBe(true);
    expect(yield* open(socketUrl)).toBe(false);
    expect(
      yield* auth.revokeClient({ headers, payload: { sessionId: authenticated.sessionId! } }),
    ).toEqual({ revoked: true });
    expect(
      yield* Effect.isFailure(
        exchangeRemoteDpopAccessToken({ ...renewal, dpopProof: yield* tokenProof }),
      ),
    ).toBe(true);

    if (discover) {
      const oauth = yield* makeEnvironmentHttpApiGroupClient(httpBaseUrl, "mcpOAuth");
      const resource = (yield* oauth.mcpProtectedResource()).resource;
      expect(resource).toBe(httpBaseUrl + "/mcp");
      const registered = yield* oauth.register({
        payload: { client_name: "Test", redirect_uris: ["http://127.0.0.1/cb"] },
      });
      const verifier = NodeCrypto.randomBytes(48).toString("base64url");
      const authorization = {
        resource,
        client_id: registered.client_id,
        redirect_uri: "http://127.0.0.1:3000/cb",
        response_type: "code",
        state: Redacted.make("client-state"),
        code_challenge_method: "S256",
        code_challenge: NodeCrypto.createHash("sha256").update(verifier).digest("base64url"),
      };
      const page = yield* oauth.approval({ headers, payload: authorization });
      if (!("csrfToken" in page) || !page.csrfToken) throw new Error("Missing MCP approval");
      const decision = {
        _tag: "browser-session",
        access: "read-only",
        csrfToken: page.csrfToken,
      } as const;
      expect(
        yield* Effect.isFailure(
          oauth.decision({
            headers,
            payload: {
              authorization: { ...authorization, code_challenge: "a".repeat(43) },
              decision,
            },
          }),
        ),
      ).toBe(true);
      const approved = yield* oauth.decision({ headers, payload: { authorization, decision } });
      const callback = new URL(approved.redirectTo);
      expect(callback.searchParams.get("state")).toBe("client-state");
      expect(callback.searchParams.get("iss")).toBe(httpBaseUrl);
      const exchange = oauth.token({
        payload: {
          grant_type: "authorization_code",
          resource,
          client_id: registered.client_id,
          redirect_uri: authorization.redirect_uri,
          code_verifier: Redacted.make(verifier),
          code: Redacted.make(callback.searchParams.get("code")!),
        },
      });
      const token = yield* exchange;
      expect(token.scope).toBe("orchestration:read");
      expect(yield* Effect.isFailure(exchange)).toBe(true);
      const outside = yield* fetchRemoteSessionState({
        httpBaseUrl,
        bearerToken: token.access_token,
      });
      expect(outside.authenticated).toBe(false);
      yield* oauth.revoke({ payload: { token: Redacted.make(token.access_token) } });
    }
  });
}

function verifyPreview(client: WsRpcProtocolClient, editable: boolean) {
  return Effect.gen(function* () {
    const threadId = ThreadId.make("archive");
    const input = { threadId, url: "localhost:8080/page", runtime: "desktop" } as const;
    expect((yield* client["preview.list"]({ threadId })).sessions).toHaveLength(0);
    if (!editable) {
      expect(yield* Effect.isFailure(client["preview.open"](input))).toBe(true);
      return;
    }
    expect(
      yield* Effect.isFailure(
        client["preview.open"]({ ...input, url: "file:///private/document" }),
      ),
    ).toBe(true);
    expect(
      Option.getOrThrow(
        yield* Stream.runHead(
          client.subscribeHtmlPreviewTheme({
            threadId,
            theme: {
              appearance: "dark",
              colors: { "--text": "#fff", "--muted": "oklch(20% 0 0)" },
            },
          }),
        ),
      ),
    ).toBe(true);
    yield* client["preview.reportProfiles"]({
      profiles: [{ id: "local-test", name: "Test", kind: "persistent" }],
      defaultProfileId: "local-test",
      recordingFrameRate: 60,
    });
    const first = yield* client["preview.open"](input);
    expect(first.profileId).toBe("local-test");
    expect(first.navStatus).toMatchObject({ _tag: "Loading", url: "http://localhost:8080/page" });
    const key = { threadId, tabId: first.tabId };
    const second = yield* client["preview.open"]({ threadId, profileId: "incognito" });
    const viewport = { _tag: "freeform", width: 560, height: 720 } as const;
    yield* client["preview.resize"]({ ...key, viewport });
    yield* client["preview.adjust"]({
      ...key,
      colorScheme: "dark",
      zoomFactor: 1.25,
      hardReload: true,
    });
    const navStatus = {
      _tag: "Success",
      url: "http://localhost:8080/page",
      title: "Cadre",
    } as const;
    yield* client["preview.reportStatus"]({
      ...key,
      navStatus,
      canGoBack: true,
      canGoForward: false,
    });
    const result = yield* client["preview.list"]({ threadId });
    expect(result.sessions).toHaveLength(2);
    expect(result.sessions.find((tab) => tab.tabId === first.tabId)).toMatchObject({
      navStatus,
      viewport,
      canGoBack: true,
      colorScheme: "dark",
      zoomFactor: 1.25,
    });
    expect(
      yield* Effect.isFailure(
        client["preview.resize"]({ ...key, threadId: ThreadId.make("other"), viewport }),
      ),
    ).toBe(true);
    yield* client["preview.clearProfile"]({ profileId: "local-test" });
    expect((yield* client["preview.list"]({ threadId })).sessions).toEqual([second]);
    yield* client["preview.close"]({ threadId });
    expect((yield* client["preview.list"]({ threadId })).sessions).toHaveLength(0);
  });
}

function verifyDiagnostics(
  client: WsRpcProtocolClient,
  editable: boolean,
  pid: number,
  httpBaseUrl: string,
  bearerToken: string,
) {
  return Effect.gen(function* () {
    const triage = client["server.prepareTriage"]({ client: { surface: "web" } });
    if (editable) {
      expect((yield* triage).prompt).toContain("[triage-playbook.md](");
    } else {
      expect(yield* Effect.isFailure(triage)).toBe(true);
    }
    const host = yield* client["server.getHostResources"]({});
    expect(host.cpuCount).toBeGreaterThan(0);
    expect(host.totalMemoryBytes).toBeGreaterThan(0);
    const storage = () =>
      client["server.getDatabaseStorage"]({}).pipe(Stream.runHead, Effect.map(Option.getOrThrow));
    expect(yield* storage()).toMatchObject({ canReclaim: editable });
    const http = yield* HttpClient.HttpClient;
    const tracesUrl = httpBaseUrl + "/api/observability/v1/traces";
    const body = yield* HttpBody.json({
      resourceSpans: [
        {
          scopeSpans: [
            {
              spans: [
                {
                  name: "rpc.test",
                  traceId: "1".repeat(32),
                  spanId: "2".repeat(16),
                  startTimeUnixNano: "1720000000000000000",
                  endTimeUnixNano: "1720000000600000000",
                  status: { code: 2, message: "do-not-store" },
                  attributes: [{ key: "secret", value: { stringValue: "do-not-store" } }],
                },
                { name: "invalid" },
              ],
            },
          ],
        },
      ],
    });
    expect((yield* http.post(tracesUrl, { body })).status).toBe(401);
    expect(
      (yield* http.post(tracesUrl, { body, headers: { authorization: "Bearer " + bearerToken } }))
        .status,
    ).toBe(editable ? 204 : 403);
    if (!editable) {
      expect(yield* Effect.isFailure(client["server.reclaimDatabaseSpace"]({}))).toBe(true);
      expect(yield* Effect.isFailure(client["server.getProcessDiagnostics"]({}))).toBe(true);
      expect(
        yield* Effect.isFailure(
          client["server.signalProcess"]({ pid, startTimeMs: 0, signal: "SIGINT" }),
        ),
      ).toBe(true);
      expect(yield* Effect.isFailure(client["preview.stopLocalServer"]({ pid, port: 1234 }))).toBe(
        true,
      );
      expect(yield* Effect.isFailure(Stream.runHead(client.subscribeResourceTelemetry({})))).toBe(
        true,
      );
      return;
    }
    const telemetry = client["server.setTelemetryTier"];
    expect((yield* telemetry({ tier: "off" })).effectiveTier).toBe("off");
    expect((yield* telemetry({ tier: "full", source: "fleet_sync" })).effectiveTier).toBe("off");
    expect(
      yield* client["server.reportClientError"]({
        runtime: "desktop",
        source: "window.error",
        errorTag: "Disabled",
      }),
    ).toBe(false);
    expect((yield* telemetry({ tier: "full" })).effectiveTier).toBe("full");
    expect(
      yield* client["server.reportClientError"]({
        runtime: "desktop",
        source: "window.error",
        errorTag: "LocalFixture",
      }),
    ).toBe(true);
    const traces = yield* client["server.getTraceDiagnostics"]({});
    expect(traces.failureCount).toBe(2);
    expect(traces.parseErrorCount).toBe(1);
    expect(traces.slowSpanCount).toBe(1);
    expect(JSON.stringify(traces)).not.toContain("do-not-store");
    expect(traces.latestFailures[0]?.name).toBe("client.error.LocalFixture");
    yield* telemetry({ tier: "off" });
    const processes = yield* client["server.getProcessDiagnostics"]({});
    expect(processes.serverPid).toBe(pid);
    expect(
      (yield* client["server.signalProcess"]({
        pid,
        startTimeMs: processes.processes[0]!.startTimeMs,
        signal: "SIGINT",
      })).signaled,
    ).toBe(false);
    expect(
      Option.getOrThrow(yield* Stream.runHead(client.subscribeDiscoveredLocalServers({}))).servers,
    ).toEqual([]);
    expect(processes.processes[0]).toMatchObject({ pid, depth: 0 });
    const snapshots = yield* client.subscribeResourceTelemetry({}).pipe(
      Stream.take(2),
      Stream.tap(() => client["server.retryResourceTelemetry"]({})),
      Stream.runCollect,
    );
    expect(snapshots[0]?.processes[0]?.identity.pid).toBe(pid);
    expect(snapshots[1]?.groups.backend.processCount).toBeGreaterThan(0);
    const input = { bucketMs: 2000, windowMs: 60000 };
    expect(
      (yield* client["server.getResourceTelemetryHistory"](input)).topProcesses[0]?.identity.pid,
    ).toBe(pid);
    expect((yield* client["server.getProcessResourceHistory"](input)).topProcesses[0]?.pid).toBe(
      pid,
    );
    yield* client["server.reclaimDatabaseSpace"]({});
    expect((yield* storage())?.reclaimableBytes).toBe(0);
  });
}

function verifySettings(client: WsRpcProtocolClient, editable: boolean) {
  return Effect.gen(function* () {
    const projectId = ProjectId.make("new-local");
    const provider = ProviderInstanceId.make("devReplay");
    const selection = { instanceId: provider, model: "multi-turn" };
    const patch = {
      favorites: [{ provider, model: selection.model }],
      projectSettingsOverrides: { [projectId]: { defaultModelSelection: selection } },
    };
    const shortcut = {
      command: "chat.new",
      key: "mod+shift+g",
      when: "!terminalFocus && (composerFocus || previewFocus)",
    } as const;
    expect((yield* client["server.getConfig"]({})).keybindings).toEqual(
      DEFAULT_RESOLVED_KEYBINDINGS,
    );
    if (!editable) {
      expect(yield* Effect.isFailure(client["server.updateSettings"]({ patch }))).toBe(true);
      expect(yield* Effect.isFailure(client["server.upsertKeybinding"](shortcut))).toBe(true);
      return;
    }
    const updates = yield* client.subscribeServerConfig({}).pipe(
      Stream.take(2),
      Stream.tap((event) =>
        event.type === "snapshot" ? client["server.updateSettings"]({ patch }) : Effect.void,
      ),
      Stream.runCollect,
    );
    expect(updates.at(-1)).toMatchObject({ type: "settingsUpdated", payload: { settings: patch } });
    expect(yield* client["server.getSettings"]({})).toMatchObject(patch);
    expect(
      yield* Effect.isFailure(
        client["server.updateSettings"]({ patch: { defaultRuntimeMode: "full-access" } }),
      ),
    ).toBe(true);
    yield* client["server.updateSettings"]({
      patch: { projectSettingsOverrides: { [projectId]: null } },
    });
    expect(
      (yield* client["server.getConfig"]({})).settings.projectSettingsOverrides[projectId],
    ).toBeUndefined();
    const result = yield* client["server.upsertKeybinding"](shortcut);
    expect(result.keybindings.at(-1)).toMatchObject({
      command: shortcut.command,
      shortcut: { key: "g", modKey: true, shiftKey: true },
    });
    yield* client["server.removeKeybinding"](shortcut);
    const restored = (yield* client["server.getConfig"]({})).keybindings;
    expect(restored).toHaveLength(DEFAULT_RESOLVED_KEYBINDINGS.length);
    expect(restored).toEqual(expect.arrayContaining([...DEFAULT_RESOLVED_KEYBINDINGS]));
  });
}

function verifyHomePreview(
  client: WsRpcProtocolClient,
  home: string,
  threadId: ThreadId,
  httpBaseUrl: string,
) {
  return Effect.gen(function* () {
    const media = (path: string) =>
      client["assets.createUrl"]({ resource: { _tag: "media-file", threadId, path } });
    const docs = NodePath.join(home, "Documents", "design");
    NodeFS.mkdirSync(docs, { recursive: true });
    const png = NodePath.join(docs, "compare-0.png");
    NodeFS.writeFileSync(png, pixelPng.dataUrl.slice(pixelPng.dataUrl.indexOf(",") + 1), "base64");
    const http = yield* HttpClient.HttpClient;
    for (const path of [png, "Documents/design/compare-0.png"]) {
      const picture = yield* http.get(httpBaseUrl + (yield* media(path)).relativeUrl);
      expect(picture.headers["content-type"]).toBe("image/png");
      expect((yield* picture.arrayBuffer).byteLength).toBe(pixelPng.sizeBytes);
    }
    expect(
      yield* Effect.isFailure(
        client["projects.writeFile"]({
          cwd: home,
          relativePath: "Documents/design/compare-0.png",
          contents: "no",
        }),
      ),
    ).toBe(true);
    const privatePng = NodePath.join(home, ".cadre", "data", "secret.png");
    NodeFS.copyFileSync(png, privatePng);
    expect(yield* Effect.isFailure(media(privatePng))).toBe(true);
    expect(yield* Effect.isFailure(media(".cadre/data/secret.png"))).toBe(true);
    if (supportsPty) {
      const alias = NodePath.join(docs, "alias.png");
      NodeFS.symlinkSync(privatePng, alias);
      expect(yield* Effect.isFailure(media(alias))).toBe(true);
    }
  });
}

function verifyAttachments(client: WsRpcProtocolClient, httpBaseUrl: string, threadId: ThreadId) {
  return Effect.gen(function* () {
    const http = yield* HttpClient.HttpClient;
    const file = { type: "file", name: "문서.txt", sizeBytes: 5, mimeType: "text/plain" } as const;
    const sign = client["attachments.createUploadUrl"];
    const mint = (attachmentId: string) =>
      client["assets.createUrl"]({ resource: { _tag: "attachment", attachmentId } });
    const post = (relativeUrl: string, text: string) =>
      http
        .post(httpBaseUrl + relativeUrl, { body: HttpBody.text(text) })
        .pipe(Effect.map((r) => r.status));
    const canceled = yield* sign(file);
    yield* client["attachments.delete"]({ attachmentId: canceled.attachmentId });
    expect(yield* post(canceled.relativeUrl, "cadre")).toBe(404);
    const bad = yield* sign(file);
    expect(yield* post(bad.relativeUrl, "shorter")).toBe(400);
    expect(yield* Effect.isFailure(mint(bad.attachmentId))).toBe(true);
    const upload = yield* sign(file);
    expect(yield* post(upload.relativeUrl, "cadre")).toBe(204);
    expect(yield* post(upload.relativeUrl, "other")).toBe(404);
    const download = yield* mint(upload.attachmentId);
    const response = yield* http.get(httpBaseUrl + download.relativeUrl);
    expect(yield* response.text).toBe("cadre");
    expect(response.headers["content-disposition"]).toContain("attachment");
    const png = pixelPng;
    const persist = client["assets.persistChatAttachments"];
    const imageInput = { threadId, messageId: MessageId.make("next"), attachments: [png] };
    expect(
      yield* Effect.isFailure(
        persist({ ...imageInput, attachments: [png, { ...png, sizeBytes: 1 }] }),
      ),
    ).toBe(true);
    const { attachments } = yield* persist(imageInput);
    const image = attachments[0]!;
    const imageUrl = yield* mint(image.id);
    const pixel = yield* http.get(httpBaseUrl + imageUrl.relativeUrl);
    expect(pixel.headers["content-type"]).toBe("image/png");
    expect((yield* pixel.arrayBuffer).byteLength).toBe(68);
    yield* client["attachments.delete"]({ attachmentId: image.id });
    expect((yield* http.get(httpBaseUrl + imageUrl.relativeUrl)).status).toBe(404);
    return { ...file, id: upload.attachmentId };
  });
}

function verifyProvider(
  client: WsRpcProtocolClient,
  home: string,
  projectId: ProjectId,
  discover: boolean,
  httpBaseUrl: string,
) {
  return Effect.gen(function* () {
    const agent = ProviderInstanceId.make("devReplay");
    const config = yield* client["server.getConfig"]({});
    const tools = client["tools.list"];
    const global = {
      name: "docs",
      definedBy: "settings",
      summary: "HTTP",
      enabled: true,
      settingsEnabled: true,
    };
    expect(yield* tools({})).toEqual({ mcpServers: [global], skills: [] });
    const gateway = client["mcpGateway.servers"];
    const globalServers = yield* gateway({});
    expect(globalServers).toMatchObject({
      enabled: false,
      servers: [{ name: "docs", unavailable: "labs-off", summary: "HTTP" }],
    });
    expect(JSON.stringify(globalServers)).not.toContain("example.invalid");
    expect(yield* client["mcpGateway.serverIcons"]({})).toMatchObject({
      icons: { docs: expect.stringMatching(/^data:image\/png/u) },
    });
    expect(yield* gateway({ projectId })).toMatchObject({
      projectId,
      servers: [{ name: "local", unavailable: "runs-locally", signIn: "no-sign-in" }],
    });
    const imports = client["tools.agentMcpServers"]({});
    if (discover)
      expect(yield* imports).toMatchObject({
        servers: [
          {
            name: "docs",
            sources: [{ agent: "devReplay" }],
            transport: { type: "http", url: "https://example.invalid/mcp" },
          },
        ],
      });
    else expect(yield* Effect.isFailure(imports)).toBe(true);
    const defaults = [
      { ...global, enabled: false, settingsEnabled: false },
      {
        name: "local",
        definedBy: "project",
        summary: NodePath.basename(HostProcess.ExecutablePath.defaultValue()),
        enabled: true,
        settingsEnabled: true,
      },
    ];
    expect((yield* tools({ projectId })).mcpServers).toEqual(defaults);
    const input = { instanceId: agent };
    const auth = client["provider.auth.subscribe"];
    if (discover) {
      expect(config.providers[0]?.models.map((m) => m.slug)).toEqual(["default"]);
      const passive = yield* client["server.refreshProviders"]({
        ...input,
        modelCatalogOnly: true,
        refreshModels: true,
      });
      expect(passive.providers[0]?.models.map((m) => m.slug)).toEqual(["default"]);
      const updates = yield* client.subscribeServerConfig({}).pipe(
        Stream.take(2),
        Stream.tap((event) =>
          event.type === "snapshot"
            ? client["server.refreshProviders"]({ ...input, refreshModels: true })
            : Effect.void,
        ),
        Stream.runCollect,
      );
      const update = updates.at(-1);
      if (update?.type !== "providerStatuses") throw new Error("Missing provider catalog");
      expect(update.payload.providers.map((p) => p.instanceId)).toEqual([
        agent,
        "secondAgent",
        ...(supportsPty ? ["native"] : []),
      ]);
      expect(
        (yield* client["server.refreshProviders"]({})).providers.map((p) => p.instanceId),
      ).toEqual([agent, "secondAgent", ...(supportsPty ? ["native"] : [])]);
      const provider = update.payload.providers[0];
      expect(provider?.models.find((m) => m.isDefault)?.name).toBe("Showcase");
      expect(provider?.models.find((m) => m.slug === "bench-stream")?.name).toBe("Long stream");
      expect((yield* client["server.getConfig"]({})).providers[0]).toEqual(provider);
      expect(Option.getOrThrow(yield* Stream.runHead(auth(input)))).toMatchObject({
        phase: "idle",
        methods: [],
        interaction: null,
      });
      expect(
        yield* Effect.isFailure(
          client["provider.auth.start"]({ ...input, methodId: "unadvertised" }),
        ),
      ).toBe(true);
      expect(yield* Effect.isFailure(client["provider.auth.logout"](input))).toBe(true);
    } else {
      const refreshed = yield* client["server.refreshProviders"]({ ...input, refreshModels: true });
      expect(refreshed.providers[0]?.models.map((m) => m.slug)).toEqual([
        "multi-turn",
        "bench-stream",
        "unavailable",
      ]);
      expect(yield* Effect.isFailure(Stream.runHead(auth(input)))).toBe(true);
    }
    const dispatch = client["orchestration.dispatchCommand"];
    const launch = (
      model: string,
      instanceId = agent,
      key = model,
      option?: { id: string; value: string },
      project = projectId,
    ) =>
      client["orchestration.launchThread"]({
        commandId: CommandId.make("launch-" + key),
        threadId: ThreadId.make("chat-" + key),
        projectId: project,
        title: "대화",
        creationSource: "web",
        generateTitle: false,
        modelSelection: { instanceId, model, ...(option ? { options: [option] } : {}) },
        runtimeMode: "approval-required",
        interactionMode: "default",
        workspaceStrategy: { type: "root" },
        initialMessage: {
          messageId: MessageId.make("first-" + key),
          text:
            key.startsWith("steering") || key === "permissions" ? "wait-for-steering" : "첫 메시지",
          attachments: [],
        },
      });
    const waitForTurn = (threadId: ThreadId, ordinal: number) =>
      client["orchestration.subscribeThread"]({ threadId }).pipe(
        Stream.takeUntil((item) => {
          const run =
            item.kind === "snapshot"
              ? item.projection.runs.find((r) => r.ordinal === ordinal)
              : item.kind === "event" && item.event.type === "run.updated"
                ? item.event.payload
                : undefined;
          return (
            run?.ordinal === ordinal && ["failed", "interrupted", "completed"].includes(run.status)
          );
        }),
        Stream.runCollect,
      );
    const first = yield* launch("multi-turn");
    const threadId = first.threadId;
    expect(first.projection.messages[0]?.text).toBe("첫 메시지");
    yield* waitForTurn(threadId, 1);
    if (!discover) yield* verifyHomePreview(client, home, threadId, httpBaseUrl);
    const attachment = yield* verifyAttachments(client, httpBaseUrl, threadId);
    const followUp = {
      type: "message.dispatch",
      commandId: CommandId.make("follow-up"),
      threadId,
      messageId: MessageId.make("next"),
      createdBy: "user",
      creationSource: "web",
      text: "후속 메시지",
      attachments: [attachment],
      deliveryIntent: "auto",
      dispatchMode: { type: "start_immediately" },
    } as const;
    expect(
      yield* Effect.isFailure(
        dispatch({ ...followUp, attachments: [{ ...attachment, name: "forged.txt" }] }),
      ),
    ).toBe(true);
    const receipt = yield* dispatch(followUp);
    yield* client["attachments.delete"]({ attachmentId: attachment.id });
    yield* client["assets.createUrl"]({
      resource: { _tag: "attachment", attachmentId: attachment.id },
    });
    expect(yield* dispatch(followUp)).toEqual(receipt);
    yield* waitForTurn(threadId, 2);
    const history = yield* client["orchestration.getThreadProjection"]({ threadId });
    expect(history.messages[2]?.attachments).toEqual([attachment]);
    expect(history.runs.map((r) => r.status)).toEqual(["completed", "completed"]);
    expect(history.messages.map((m) => m.text)).toEqual([
      "첫 메시지",
      "first fixture turn complete",
      "후속 메시지",
      "second fixture turn complete",
    ]);
    expect(history.visibleTurnItems).toHaveLength(4);
    expect(history.messages.every((m) => !m.streaming)).toBe(true);
    const change = {
      type: "thread.tool-overrides.set",
      threadId,
      commandId: CommandId.make("tools-off"),
      toolOverrides: { mcpServers: { local: false } },
    } as const;
    yield* dispatch(change);
    expect((yield* tools({ threadId })).mcpServers).toEqual([
      defaults[0],
      { ...defaults[1], enabled: false },
    ]);
    expect((yield* tools({ projectId })).mcpServers).toEqual(defaults);
    expect(
      (yield* client["orchestration.getThreadProjection"]({ threadId })).thread.toolOverrides,
    ).toEqual(change.toolOverrides);
    yield* dispatch({ ...change, commandId: CommandId.make("tools-reset"), toolOverrides: {} });
    expect((yield* tools({ threadId })).mcpServers).toEqual(defaults);
    const search = { query: "메시지", projectIds: [projectId] };
    const matches = yield* client["orchestration.searchThreads"](search);
    expect(matches.matches).toMatchObject([
      { threadId, projectId, source: "user", hits: 2, messageId: "next", snippet: "후속 메시지" },
    ]);
    expect(
      (yield* client["orchestration.searchThreads"]({ ...search, projectIds: [] })).matches,
    ).toEqual([]);
    const find = { threadId, query: "fixture", offset: -1 };
    const selected = yield* client["orchestration.searchThread"](find);
    expect(selected).toMatchObject({
      complete: true,
      totalMatches: 2,
      activeIndex: 1,
      match: { entryId: history.messages[3]!.id, occurrence: 0 },
    });
    const streamMatches = yield* Stream.runCollect(
      client["orchestration.searchThreadStream"]({
        ...find,
        start: { entryId: history.messages[3]!.id, occurrence: 0 },
      }),
    );
    expect(streamMatches).toMatchObject([
      { totalMatches: 2, activeIndex: 0, match: { entryId: history.messages[1]!.id } },
    ]);
    expect(
      (yield* client["orchestration.getThreadFamily"]({ threadId })).threads.map((row) => row.id),
    ).toEqual([threadId]);
    expect(
      (yield* client["orchestration.getOlderSettledThreads"]({
        before: { settledAt: "2026-01-01T00:00:00.000Z" },
        limit: 0,
        projectIds: [projectId],
      })).counts,
    ).toEqual([]);
    const visitTime = "2026-03-01T00:00:00.000Z";
    const changes = [
      { type: "thread.visit", visitedAt: visitTime, opened: true, searchQuery: "Cadre" },
      { type: "thread.visit", visitedAt: "2026-01-01T00:00:00.000Z" },
      { type: "thread.tag.set", tag: "개발", tagged: true },
      { type: "thread.metadata.update", threadColor: "blue" },
    ] as const;
    for (const [i, command] of changes.entries()) {
      yield* dispatch({ ...command, threadId, commandId: CommandId.make("organize-" + i) });
    }
    const family = () =>
      client["orchestration.getThreadFamily"]({ threadId }).pipe(
        Effect.map((result) => result.threads[0]!),
      );
    expect(yield* family()).toMatchObject({
      threadColor: "blue",
      tags: ["개발"],
      opens: { score: 1, picks: [{ query: "cadre" }] },
      lastVisitedAt: DateTime.makeUnsafe(visitTime),
      updatedAt: history.thread.updatedAt,
    });
    expect(
      yield* Effect.isFailure(
        dispatch({
          type: "thread.group.set",
          threadId,
          commandId: CommandId.make("removed-group-command"),
          expectedGroup: null,
          group: null,
        }),
      ),
    ).toBe(true);
    const settle = {
      type: "thread.settle",
      threadId,
      commandId: CommandId.make("settle"),
    } as const;
    expect(
      yield* Effect.isFailure(dispatch({ ...settle, expectedLatestRunId: history.runs[0]!.id })),
    ).toBe(true);
    const settleCommand = { ...settle, expectedLatestRunId: history.runs[1]!.id };
    const terminalKey = { threadId, terminalId: "settle" };
    if (supportsPty) {
      yield* client["terminal.open"]({ ...terminalKey, cwd: home, stopOnSettle: true });
      yield* Stream.runHead(
        client["terminal.attach"]({ ...terminalKey, resume: true, stopOnSettle: false }),
      );
    }
    yield* dispatch(settleCommand);
    if (supportsPty) {
      expect(yield* Effect.isFailure(Stream.runHead(client["terminal.observe"](terminalKey)))).toBe(
        true,
      );
      expect(yield* Effect.isFailure(client["terminal.open"]({ ...terminalKey, cwd: home }))).toBe(
        true,
      );
    }
    const archived = yield* client["orchestration.getArchivedShellSnapshot"]({});
    expect(archived.threads.some((t) => t.id === threadId)).toBe(true);
    yield* dispatch({
      type: "thread.unsettle",
      reason: "user",
      threadId,
      commandId: CommandId.make("thread.unsettle"),
    });
    if (supportsPty) {
      const next = yield* client["terminal.open"]({
        ...terminalKey,
        cwd: home,
        stopOnSettle: true,
      });
      yield* dispatch(settleCommand);
      expect((yield* client["terminal.open"]({ ...terminalKey, cwd: home })).pid).toBe(next.pid);
      yield* client["terminal.close"]({ ...terminalKey, deleteHistory: true });
    }
    const update = [
      { type: "thread.active.reorder", orderKey: "a" },
      { type: "thread.snooze", snoozedUntil: "2099-01-01T00:00:00.000Z" },
      { type: "thread.unsnooze", reason: "user" },
      { type: "thread.pin", orderKey: "b" },
      { type: "thread.pin.reorder", orderKey: "c" },
    ] as const;
    for (const command of update) {
      yield* dispatch({ ...command, threadId, commandId: CommandId.make(command.type) });
    }
    expect(yield* family()).toMatchObject({
      pinOrderKey: "c",
      snoozedUntil: null,
      settledOverride: "active",
      activeOrderKey: "a",
    });
    for (const command of [
      { type: "thread.unpin" },
      { type: "thread.mark-unread" },
      { type: "thread.tag.set", tag: "개발", tagged: false },
      { type: "thread.metadata.update", threadColor: null },
    ] as const) {
      yield* dispatch({ ...command, threadId, commandId: CommandId.make("reset-" + command.type) });
    }
    expect(
      yield* Effect.isFailure(
        dispatch({
          type: "thread.pin.reorder",
          threadId,
          orderKey: "d",
          commandId: CommandId.make("stale-order"),
        }),
      ),
    ).toBe(true);
    const after = yield* family();
    expect(after).toMatchObject({ tags: [], threadColor: null, pinnedAt: null, pinOrderKey: null });
    expect(DateTime.toEpochMillis(after.lastVisitedAt!)).toBe(
      DateTime.toEpochMillis(after.latestRunCompletedAt!) - 1,
    );
    const long = yield* launch("bench-stream");
    const runId = long.projection.runs[0]!.id;
    const stream = yield* client["orchestration.subscribeThread"]({
      threadId: long.threadId,
      acceptTextDeltas: true,
    }).pipe(
      Stream.takeUntil((item) => item.kind === "text-delta"),
      Stream.runCollect,
    );
    const delta = stream.at(-1);
    if (delta?.kind !== "text-delta" || delta.target !== "message") {
      throw new Error("Expected a streamed message delta");
    }
    const base = stream
      .flatMap((item) =>
        item.kind === "snapshot"
          ? item.projection.messages.filter((m) => m.streaming)
          : item.kind === "event" && item.event.type === "message.updated"
            ? [item.event.payload]
            : [],
      )
      .at(-1);
    expect(delta.id).toBe(base?.id);
    expect(delta.offset).toBe(base?.text.length);
    expect(delta.mirrorItemId).toBeDefined();
    expect(delta.chunk.length).toBeGreaterThan(0);
    expect(
      yield* Effect.isFailure(
        dispatch({
          ...followUp,
          commandId: CommandId.make("while-streaming"),
          dispatchMode: { type: "steer_active", targetRunId: history.runs[0]!.id },
          threadId: long.threadId,
          messageId: MessageId.make("busy"),
        }),
      ),
    ).toBe(true);
    const auto = {
      ...followUp,
      threadId: long.threadId,
      commandId: CommandId.make("while-streaming"),
      messageId: MessageId.make("busy"),
    };
    const autoReceipt = yield* dispatch(auto);
    expect(yield* dispatch(auto)).toEqual(autoReceipt);
    expect(
      (yield* client["orchestration.getThreadProjection"]({ threadId: long.threadId })).runs.at(-1),
    ).toMatchObject({ status: "queued", userMessageId: auto.messageId });
    expect(
      yield* Effect.isFailure(
        dispatch({ ...change, commandId: CommandId.make("busy-tools"), threadId: long.threadId }),
      ),
    ).toBe(true);
    const forceStop = client["orchestration.forceStopThread"];
    expect(
      yield* Effect.flip(forceStop({ threadId: long.threadId, runId: history.runs[0]!.id })),
    ).toMatchObject({
      _tag: "OrchestrationV2ForceStopThreadError",
      reason: "superseded",
    });
    const verifySteering = (instance: ProviderInstanceId, model: string, fromQueue: boolean) =>
      Effect.gen(function* () {
        const key = "steering-" + instance;
        const { threadId } = yield* launch(model, instance, key);
        yield* client["orchestration.subscribeThread"]({ threadId }).pipe(
          Stream.filter((item) =>
            item.kind === "snapshot"
              ? item.projection.messages.some((message) => message.text === "before")
              : item.kind === "event" &&
                item.event.type === "message.updated" &&
                item.event.payload.text === "before",
          ),
          Stream.runHead,
        );
        const read = () => client["orchestration.getThreadProjection"]({ threadId });
        const active = yield* read();
        const targetRunId = active.runs[0]!.id;
        expect(
          threadCanSteer(active, {
            activeRunId: targetRunId,
            compactionRunning: false,
            compactCommandIsActive: false,
          }),
        ).toBe(true);
        expect(threadSteersWithImages(active)).toBe(true);
        expect(deriveThreadQueueWorkflowState(active).canPromoteToSteer).toBe(true);
        const messageId = MessageId.make(key);
        const { attachments } = yield* client["assets.persistChatAttachments"]({
          threadId,
          messageId,
          attachments: [pixelPng],
        });
        yield* dispatch({
          ...followUp,
          threadId,
          messageId,
          commandId: CommandId.make(key),
          text: "redirect",
          attachments,
          dispatchMode: fromQueue
            ? { type: "queue_after_active" }
            : { type: "steer_active", targetRunId },
        });
        if (fromQueue)
          yield* dispatch({
            threadId,
            type: "queued-message.promote-to-steer",
            commandId: CommandId.make("promote-" + key),
            queuedRunId: (yield* read()).runs.at(-1)!.id,
            targetRunId,
          });
        yield* waitForTurn(threadId, 1);
        const view = yield* read();
        expect(view.messages.map((m) => m.text)).toEqual([
          "wait-for-steering",
          "before",
          "redirect",
          "after",
        ]);
        expect(
          view.turnItems.find((i) => i.type === "user_message" && i.text === "redirect"),
        ).toMatchObject({
          runId: targetRunId,
          inputIntent: "steer",
        });
        expect(view.runs.map((r) => r.status)).toEqual(["completed", "cancelled"]);
      });
    if (discover) {
      const second = ProviderInstanceId.make("secondAgent");
      expect(yield* Effect.isFailure(launch("unavailable", second, "bad-second"))).toBe(true);
      expect(
        yield* Effect.isFailure(
          launch("multi-turn", ProviderInstanceId.make("absent"), "bad-instance"),
        ),
      ).toBe(true);
      const effortCatalog = yield* client["server.refreshProviders"]({
        instanceId: second,
        refreshModels: true,
      });
      expect(
        effortCatalog.providers.find((v) => v.instanceId === second)?.models[0]?.capabilities
          ?.optionDescriptors,
      ).toMatchObject([
        {
          id: "depth",
          role: "reasoning",
          currentValue: "low",
          options: [{ id: "low" }, { id: "high" }],
        },
      ]);
      yield* verifySteering(second, "multi-turn", false);
      const other = yield* launch("multi-turn", second, "other-agent", {
        id: "depth",
        value: "high",
      });
      expect((yield* tools({ threadId: other.threadId })).mcpServers).toEqual([]);
      yield* waitForTurn(other.threadId, 1);
      const otherView = yield* client["orchestration.getThreadProjection"]({
        threadId: other.threadId,
      });
      expect(otherView.runs[0]).toMatchObject({ providerInstanceId: second, status: "completed" });
      const providerThreadId = otherView.thread.activeProviderThreadId;
      expect(providerThreadId).toBeTruthy();
      expect(otherView.runs[0]?.providerThreadId).toBe(providerThreadId);
      expect(otherView.providerThreads).toMatchObject([
        {
          id: providerThreadId,
          appThreadId: other.threadId,
          providerInstanceId: second,
          status: "idle",
          firstRunOrdinal: 1,
          lastRunOrdinal: 1,
        },
      ]);
      expect(otherView.messages[1]?.text).toBe("effort=high");
      const parent = yield* launch("multi-turn", second, "delegate");
      yield* waitForTurn(parent.threadId, 1);
      yield* dispatch({
        ...followUp,
        threadId: parent.threadId,
        commandId: CommandId.make("request-delegate"),
        messageId: MessageId.make("request-delegate"),
        text: "delegate-once",
        attachments: [],
      });
      yield* waitForTurn(parent.threadId, 2);
      const projection = () =>
        client["orchestration.getThreadProjection"]({ threadId: parent.threadId });
      expect((yield* projection()).subagents).toMatchObject([{ origin: "app_owned" }]);
      yield* waitForTurn(parent.threadId, 3);
      const completed = yield* projection();
      expect(completed.subagents).toMatchObject([
        { status: "completed", result: "effort=low", completionDelivery: { state: "delivered" } },
      ]);
      expect(completed.messages.filter((m) => m.notification)).toHaveLength(1);
      expect(
        completed.visibleTurnItems.filter(({ item }) => item.type === "notification"),
      ).toHaveLength(1);
      const forkId = ThreadId.make("forked-other");
      const fork = {
        type: "thread.fork",
        createdBy: "user",
        creationSource: "mobile",
        commandId: CommandId.make("fork-other"),
        targetThreadId: forkId,
        sourceThreadId: other.threadId,
        sourcePoint: { type: "run", runId: otherView.runs[0]!.id },
      } as const;
      expect(yield* Effect.isFailure(dispatch({ ...fork, sourceThreadId: threadId }))).toBe(true);
      yield* dispatch(fork);
      yield* dispatch({
        ...followUp,
        threadId: forkId,
        commandId: CommandId.make("ask-fork"),
        messageId: MessageId.make("new-question"),
        text: "fork-question",
        attachments: [],
      });
      yield* waitForTurn(forkId, 1);
      const forkView = yield* client["orchestration.getThreadProjection"]({ threadId: forkId });
      expect(forkView.messages.at(-1)?.text).toBe("inherited");
      expect(forkView.thread.activeProviderThreadId).not.toBe(providerThreadId);
      expect(forkView.visibleTurnItems.some((item) => item.item.type === "fork")).toBe(true);
      const switchTarget = {
        type: "provider.switch",
        threadId: forkId,
        commandId: CommandId.make("switch-away"),
        modelSelection: { instanceId: agent, model: "approval" },
      } as const;
      const switched = yield* dispatch(switchTarget);
      expect(yield* dispatch(switchTarget)).toEqual(switched);
      expect(
        (yield* client["orchestration.getThreadProjection"]({ threadId: forkId })).thread
          .providerInstanceId,
      ).toBe(agent);
      yield* dispatch({
        ...followUp,
        threadId: forkId,
        messageId: MessageId.make("away-message"),
        commandId: CommandId.make("ask-away"),
        attachments: [],
        text: "away-question",
      });
      yield* client["orchestration.subscribeThread"]({ threadId: forkId }).pipe(
        Stream.takeUntil((item) =>
          item.kind === "snapshot"
            ? item.projection.runtimeRequests.some((r) => r.status === "pending")
            : item.kind === "event" &&
              item.event.type === "runtime-request.updated" &&
              item.event.payload.status === "pending",
        ),
        Stream.runDrain,
      );
      const away = yield* client["orchestration.getThreadProjection"]({ threadId: forkId });
      const interrupted = away.runs.at(-1)!.id;
      yield* dispatch({
        type: "run.interrupt",
        threadId: forkId,
        commandId: CommandId.make("stop-away"),
        runId: interrupted,
      });
      const resume = {
        type: "message.dispatch",
        threadId: forkId,
        messageId: MessageId.make("switch-back-message"),
        commandId: CommandId.make("switch-back"),
        createdBy: "user",
        creationSource: "web",
        dispatchMode: { type: "start_immediately" },
        manualContinuationOfRunId: interrupted,
        attachments: [],
        text: "Continue where you left off.",
        modelSelection: { instanceId: second, model: "multi-turn" },
      } as const;
      const resumed = yield* dispatch(resume);
      expect(yield* dispatch(resume)).toEqual(resumed);
      yield* waitForTurn(forkId, 3);
      expect(
        yield* Effect.isFailure(
          dispatch({
            ...resume,
            commandId: CommandId.make("stale-resume"),
            messageId: MessageId.make("stale-message"),
          }),
        ),
      ).toBe(true);
      const returned = yield* client["orchestration.getThreadProjection"]({ threadId: forkId });
      expect(returned.runs.at(-1)).toMatchObject({
        status: "completed",
        manualContinuationOfRunId: interrupted,
      });
      expect(returned.thread.providerInstanceId).toBe(second);
      expect(returned.thread.activeProviderThreadId).not.toBe(
        forkView.thread.activeProviderThreadId,
      );
      expect(returned.messages.at(-1)?.text).toBe("inherited");
      const suggestion = () =>
        Stream.runHead(
          client["orchestration.subscribePromptSuggestion"]({ threadId: other.threadId }),
        ).pipe(Effect.map(Option.getOrThrow));
      expect(yield* suggestion()).toEqual({ runId: otherView.runs[0]?.id, text: "다음 단계" });
      const title = { instanceId: second, model: "multi-turn" };
      const prediction = { instanceId: agent, model: "multi-turn" };
      yield* client["server.updateSettings"]({
        patch: { textGenerationModelSelection: title, promptSuggestionModelSelection: prediction },
      });
      expect(yield* suggestion()).toBeNull();
      expect(yield* client["server.getSettings"]({})).toMatchObject({
        textGenerationModelSelection: title,
        promptSuggestionModelSelection: prediction,
      });
      yield* client["server.updateSettings"]({
        patch: { promptSuggestionModelSelection: null, promptSuggestionsEnabled: false },
      });
      expect(yield* client["server.getSettings"]({})).toMatchObject({
        textGenerationModelSelection: title,
        promptSuggestionModelSelection: null,
      });
      expect(yield* suggestion()).toBeNull();
      expect(otherView.turnItems.filter((i) => i.type === "dynamic_tool")).toMatchObject([
        { toolName: "Query", status: "completed", input: { page: 1 }, output: "ok" },
      ]);
      expect(
        yield* Effect.isFailure(
          dispatch({
            type: "thread.runtime-mode.set",
            threadId: other.threadId,
            commandId: CommandId.make("acp-writes"),
            runtimeMode: "auto-accept-edits",
          }),
        ),
      ).toBe(true);
      const merge = {
        type: "thread.merge_back",
        createdBy: "user",
        creationSource: "web",
        commandId: CommandId.make("merge-fork"),
        sourceThreadId: forkId,
        targetThreadId: other.threadId,
        sourcePoint: { type: "run", runId: forkView.runs[0]!.id },
      } as const;
      expect(yield* Effect.isFailure(dispatch({ ...merge, targetThreadId: threadId }))).toBe(true);
      const transfer = yield* dispatch(merge);
      expect(yield* dispatch(merge)).toEqual(transfer);
      yield* dispatch({ ...merge, commandId: CommandId.make("replace-merge") });
      const nextSelection = {
        instanceId: second,
        model: "multi-turn",
        options: [{ id: "depth", value: "low" }],
      };
      const setModel = {
        type: "thread.model-selection.set",
        threadId: other.threadId,
        commandId: CommandId.make("acp-depth"),
        modelSelection: nextSelection,
      } as const;
      const session = otherView.providerSessions[0]!;
      expect(session.status).toBe("ready");
      expect(otherView.providerThreads[0]?.providerSessionId).toBe(session.id);
      const detach = {
        type: "provider-session.detach",
        threadId: other.threadId,
        commandId: CommandId.make("detach-previous"),
        providerSessionId: session.id,
        reason: "restart",
      } as const;
      expect(yield* Effect.isFailure(dispatch({ ...detach, threadId: forkId }))).toBe(true);
      const detached = yield* dispatch(detach);
      expect(yield* dispatch(detach)).toEqual(detached);
      expect(
        (yield* client["orchestration.getThreadProjection"]({ threadId: other.threadId }))
          .providerSessions,
      ).toEqual([]);
      const updated = yield* dispatch(setModel);
      expect(yield* dispatch(setModel)).toEqual(updated);
      expect(
        yield* Effect.isFailure(
          dispatch({
            ...setModel,
            commandId: CommandId.make("move-unavailable"),
            modelSelection: { instanceId: agent, model: "not-configured" },
          }),
        ),
      ).toBe(true);
      yield* dispatch({
        ...followUp,
        threadId: other.threadId,
        commandId: CommandId.make("lower-depth"),
        messageId: MessageId.make("go-low"),
        attachments: [],
      });
      yield* waitForTurn(other.threadId, 2);
      const merged = yield* client["orchestration.getThreadProjection"]({
        threadId: other.threadId,
      });
      expect(merged.messages.at(-1)?.text).toBe("merged low");
      expect(merged.providerSessions).toHaveLength(1);
      expect(merged.providerSessions[0]?.id).not.toBe(session.id);
      expect(yield* dispatch(detach)).toEqual(detached);
      expect(
        merged.contextTransfers
          .filter((t) => t.type === "merge_back")
          .map((t) => t.status)
          .sort(),
      ).toEqual(["consumed", "superseded"]);
      expect(merged.contextHandoffs.at(-1)?.targetRunId).toBe(merged.runs.at(-1)?.id);
      yield* dispatch({
        ...followUp,
        threadId: other.threadId,
        commandId: CommandId.make("after-merge"),
        messageId: MessageId.make("after-merge"),
        attachments: [],
      });
      yield* waitForTurn(other.threadId, 3);
      expect(
        (yield* client["orchestration.getThreadProjection"]({
          threadId: other.threadId,
        })).messages.at(-1)?.text,
      ).toBe("effort=low");
      const workspaceRoot = NodeFS.mkdtempSync(NodePath.join(home, "session-project-"));
      const projectHistory = ProjectId.make("history-project");
      yield* client["projects.mutate"]({
        type: "project.create",
        projectId: projectHistory,
        commandId: CommandId.make("history-project"),
        title: "History",
        workspaceRoot,
      });
      const scope = { instanceId: second, projectId: projectHistory };
      const history = client["server.listAcpRegistrySessions"];
      const copy = client["server.importAcpRegistrySession"];
      const erase = client["server.deleteAcpRegistrySession"];
      const page = yield* history(scope);
      expect(page).toMatchObject({
        canLoad: true,
        canDelete: true,
        nextCursor: "page2",
        sessions: [{ sessionId: "unused" }],
      });
      expect(yield* Effect.isFailure(erase({ ...scope, sessionId: "other" }))).toBe(true);
      expect(yield* erase({ ...scope, sessionId: "unused" })).toEqual({ deleted: true });
      expect(yield* Effect.isFailure(copy({ ...scope, sessionId: "broken" }))).toBe(true);
      const source = { ...scope, sessionId: "past" };
      const imported = yield* copy(source);
      expect(imported.imported).toBe(true);
      expect(yield* copy(source)).toEqual({ threadId: imported.threadId, imported: false });
      expect(yield* Effect.isFailure(erase(source))).toBe(true);
      expect(
        (yield* history({ ...scope, cursor: "page2" })).sessions.map((s) => s.importedThreadId),
      ).toEqual([imported.threadId, null]);
      yield* dispatch({
        ...followUp,
        threadId: imported.threadId,
        commandId: CommandId.make("continue-history"),
        messageId: MessageId.make("continue-history"),
        text: "continue",
        attachments: [],
      });
      yield* waitForTurn(imported.threadId, 3);
      const loaded = yield* client["orchestration.getThreadProjection"]({
        threadId: imported.threadId,
      });
      expect(loaded.messages.map((m) => m.text)).toEqual([
        "history",
        "answer one",
        "again",
        "two",
        "continue",
        "effort=low",
      ]);

      if (supportsPty) {
        const instanceId = ProviderInstanceId.make("native");
        const account = { instanceId };
        const initial = Option.getOrThrow(yield* Stream.runHead(auth(account)));
        expect(initial.methods?.[0]?.id).toBe("chatgpt");
        yield* client["provider.auth.start"]({ ...account, methodId: "chatgpt" });
        const waiting = Option.getOrThrow(
          yield* auth(account).pipe(
            Stream.filter((state) => state.interaction?.type === "browser"),
            Stream.runHead,
          ),
        );
        if (!waiting.flowId || !waiting.interaction) throw new Error("Missing login prompt");
        const respond = {
          ...account,
          flowId: waiting.flowId,
          interactionId: waiting.interaction.id,
          response: { type: "browser", action: "accept" },
        } as const;
        expect(
          yield* Effect.isFailure(client["provider.auth.respond"]({ ...respond, flowId: "stale" })),
        ).toBe(true);
        yield* client["provider.auth.respond"](respond);
        const finished = Option.getOrThrow(
          yield* auth(account).pipe(
            Stream.filter((state) => state.phase === "succeeded" || state.phase === "failed"),
            Stream.runHead,
          ),
        );
        expect(finished.phase).toBe("succeeded");
        const catalog = (yield* client["server.getConfig"]({})).providers.find(
          (p) => p.instanceId === instanceId,
        );
        expect(catalog).toMatchObject({
          driver: "codex",
          status: "ready",
          auth: { status: "authenticated" },
          models: [
            {
              slug: "fixture",
              isDefault: true,
              aliases: ["default"],
              capabilities: { optionDescriptors: [{ id: "reasoningEffort" }] },
            },
          ],
        });
        const chooseProvider = (
          command: string,
          modelSelection: { instanceId: ProviderInstanceId; model: string },
        ) =>
          dispatch({
            type: "thread.model-selection.set",
            threadId: forkId,
            commandId: CommandId.make(command),
            modelSelection,
          });
        const codexSelection = { instanceId, model: "fixture" };
        yield* chooseProvider("switch-to-codex", codexSelection);
        yield* dispatch({
          type: "thread.runtime-mode.set",
          threadId: forkId,
          commandId: CommandId.make("codex-full"),
          runtimeMode: "full-access",
        });
        yield* chooseProvider("switch-to-supervised-only", switchTarget.modelSelection);
        const switchedThread = () =>
          client["orchestration.getThreadProjection"]({ threadId: forkId });
        expect((yield* switchedThread()).thread).toMatchObject({
          providerInstanceId: agent,
          runtimeMode: "approval-required",
        });
        yield* chooseProvider("return-to-codex", codexSelection);
        expect((yield* switchedThread()).thread.runtimeMode).toBe("approval-required");
        yield* chooseProvider("pick-supervised-before-inline-switch", switchTarget.modelSelection);
        const nextOrdinal = (yield* switchedThread()).runs.at(-1)!.ordinal + 1;
        yield* dispatch({
          ...followUp,
          threadId: forkId,
          commandId: CommandId.make("inline-switch-and-raise"),
          messageId: MessageId.make("return-full"),
          attachments: [],
          modelSelection: codexSelection,
          turnModes: { runtimeMode: "full-access", interactionMode: "default" },
        });
        yield* waitForTurn(forkId, nextOrdinal);
        expect((yield* switchedThread()).thread).toMatchObject({
          providerInstanceId: instanceId,
          runtimeMode: "full-access",
        });
        expect((yield* switchedThread()).messages.at(-1)?.text).toBe("full-access confirmed");
        const steering = yield* launch(
          "fixture",
          instanceId,
          "steering",
          { id: "reasoningEffort", value: "high" },
          projectHistory,
        );
        const steerThread = { threadId: steering.threadId };
        const steerFeed = client["orchestration.subscribeThread"](steerThread);
        yield* steerFeed.pipe(
          Stream.filter((item) =>
            item.kind === "snapshot"
              ? item.projection.messages.some((m) => m.text === "waiting ")
              : item.kind === "event" &&
                item.event.type === "message.updated" &&
                item.event.payload.text === "waiting ",
          ),
          Stream.runHead,
        );
        const uploadPixel = (id: string) =>
          client["assets.persistChatAttachments"]({
            ...steerThread,
            messageId: MessageId.make(id),
            attachments: [pixelPng],
          });
        const direct = {
          ...followUp,
          ...steerThread,
          commandId: CommandId.make("direct-steer"),
          turnModes: { runtimeMode: "full-access", interactionMode: "default" },
          messageId: MessageId.make("inline-steer"),
          modelSelection: steering.projection.thread.modelSelection,
          attachments: (yield* uploadPixel("inline-steer")).attachments,
          deliveryIntent: "steer",
          text: "inline-steer",
        } as const;
        const directed = yield* dispatch(direct);
        expect(yield* dispatch(direct)).toEqual(directed);
        yield* steerFeed.pipe(
          Stream.filter((item) => {
            const items =
              item.kind === "snapshot"
                ? item.projection.turnItems
                : item.kind === "event" && item.event.type === "turn-item.updated"
                  ? [item.event.payload]
                  : [];
            return items.some(
              (i) =>
                i.type === "user_message" && i.inputIntent === "steer" && i.text === "inline-steer",
            );
          }),
          Stream.runHead,
        );
        yield* dispatch({
          ...followUp,
          ...steerThread,
          commandId: CommandId.make("enqueue-steer"),
          messageId: MessageId.make("steering-input"),
          text: "follow-steer",
          attachments: (yield* uploadPixel("steering-input")).attachments,
          dispatchMode: { type: "queue_after_active" },
        });
        const queued = yield* client["orchestration.getThreadProjection"](steerThread);
        const promote = {
          ...steerThread,
          type: "queued-message.promote-to-steer",
          commandId: CommandId.make("steer"),
          queuedRunId: queued.runs.at(-1)!.id,
          targetRunId: queued.runs[0]!.id,
        } as const;
        expect(
          yield* Effect.isFailure(dispatch({ ...promote, targetRunId: promote.queuedRunId })),
        ).toBe(true);
        const sent = yield* dispatch(promote);
        expect(yield* dispatch(promote)).toEqual(sent);
        yield* steerFeed.pipe(
          Stream.filter((item) =>
            item.kind === "snapshot"
              ? item.projection.runs[0]?.status === "completed"
              : item.kind === "event" &&
                item.event.type === "run.updated" &&
                item.event.payload.status === "completed",
          ),
          Stream.runHead,
        );
        const steered = yield* client["orchestration.getThreadProjection"](steerThread);
        expect(steered.thread.runtimeMode).toBe("approval-required");
        expect(steered.runs.slice(1).map((r) => r.status)).toEqual(["cancelled", "cancelled"]);
        expect(
          steered.messages
            .filter((m) => m.text.endsWith("-steer"))
            .map((m) => m.attachments?.[0]?.name),
        ).toEqual(["pixel.png", "pixel.png"]);
        expect(steered.messages.map((m) => m.text)).toEqual([
          "wait-for-steering",
          "waiting ",
          "inline-steer",
          "follow-steer",
          "received",
        ]);
        expect(
          steered.turnItems.find((i) => i.type === "user_message" && i.text === "follow-steer"),
        ).toMatchObject({ inputIntent: "steer", runId: promote.targetRunId });
        const live = yield* launch(
          "fixture",
          instanceId,
          "permissions",
          { id: "reasoningEffort", value: "high" },
          projectHistory,
        );
        const liveThread = { threadId: live.threadId };
        yield* client["orchestration.subscribeThread"](liveThread).pipe(
          Stream.filter((item) =>
            item.kind === "snapshot"
              ? item.projection.messages.some((m) => m.text === "waiting ")
              : item.kind === "event" &&
                item.event.type === "message.updated" &&
                item.event.payload.text === "waiting ",
          ),
          Stream.runHead,
        );
        const modeChange = {
          type: "thread.runtime-mode.set",
          ...liveThread,
          commandId: CommandId.make("raise-mode"),
          runtimeMode: "full-access",
          expectedProviderInstanceId: instanceId,
          restartRunId: live.projection.runs[0]!.id,
        } as const;
        const changed = yield* dispatch(modeChange);
        expect(yield* dispatch(modeChange)).toEqual(changed);
        yield* waitForTurn(live.threadId, 2);
        const continued = yield* client["orchestration.getThreadProjection"](liveThread);
        expect(continued.thread.runtimeMode).toBe("full-access");
        expect(continued.runs.map((r) => r.status)).toEqual(["interrupted", "completed"]);
        expect(continued.messages.at(-1)?.text).toBe("full-access confirmed");
        expect(
          yield* Effect.isFailure(
            dispatch({
              ...modeChange,
              commandId: CommandId.make("stale-mode"),
              runtimeMode: "approval-required",
            }),
          ),
        ).toBe(true);
        yield* dispatch({
          ...followUp,
          ...liveThread,
          attachments: [],
          commandId: CommandId.make("full-active"),
          messageId: MessageId.make("wait-full"),
          text: "wait-full",
        });
        yield* client["orchestration.subscribeThread"](liveThread).pipe(
          Stream.filter((item) =>
            item.kind === "snapshot"
              ? item.projection.messages.some((m) => m.text === "waiting for downgrade ")
              : item.kind === "event" &&
                item.event.type === "message.updated" &&
                item.event.payload.text === "waiting for downgrade ",
          ),
          Stream.runHead,
        );
        const activeFull = (yield* client["orchestration.getThreadProjection"](liveThread)).runs.at(
          -1,
        )!;
        yield* dispatch({
          ...followUp,
          ...liveThread,
          attachments: [],
          commandId: CommandId.make("limited-steer"),
          messageId: MessageId.make("limited-steer"),
          text: "saved followup",
          deliveryIntent: "steer",
          turnModes: { runtimeMode: "approval-required", interactionMode: "default" },
        });
        expect(
          (yield* client["orchestration.getThreadProjection"](liveThread)).runs.at(-1),
        ).toMatchObject({ status: "queued", queuedModes: { runtimeMode: "approval-required" } });
        yield* dispatch({
          ...modeChange,
          commandId: CommandId.make("lower-mode"),
          runtimeMode: "approval-required",
          restartRunId: activeFull.id,
        });
        yield* waitForTurn(live.threadId, 5);
        const downgraded = yield* client["orchestration.getThreadProjection"](liveThread);
        expect(downgraded.thread.runtimeMode).toBe("approval-required");
        expect(downgraded.runs.at(-1)?.status).toBe("completed");
        expect(downgraded.messages.at(-1)?.text).toBe("supervised confirmed");
        expect(downgraded.runs.find((run) => run.ordinal === 4)?.queueHeld).toBe(true);
        yield* dispatch({
          type: "queue.resume",
          ...liveThread,
          commandId: CommandId.make("release-after-lowering"),
        });
        yield* waitForTurn(live.threadId, 4);
        expect(
          (yield* client["orchestration.getThreadProjection"](liveThread)).runs.find(
            (run) => run.ordinal === 4,
          )?.status,
        ).toBe("completed");
        expect(
          (yield* client["orchestration.getThreadProjection"](liveThread)).messages.at(-1)?.text,
        ).toBe("supervised confirmed");
        const refreshed = yield* client.subscribeServerConfig({}).pipe(
          Stream.map((event) =>
            event.type === "snapshot"
              ? event.config.providers
              : event.type === "providerStatuses"
                ? event.payload.providers
                : [],
          ),
          Stream.map(
            (providers) => providers.find((p) => p.instanceId === instanceId)?.usageLimits,
          ),
          Stream.filter(
            (limits) => !!limits && limits.checkedAt !== catalog?.usageLimits?.checkedAt,
          ),
          Stream.runHead,
        );
        expect(Option.getOrThrow(refreshed)?.windows[0]?.usedPercent).toBe(46);
        expect(
          (yield* client["server.refreshProviders"]({ ...account, limitsOnly: true })).providers[0]
            ?.usageLimits,
        ).toMatchObject({
          windows: [
            { kind: "session", usedPercent: 46 },
            { kind: "weekly", usedPercent: 72 },
            { id: "individual", usedPercent: 34 },
          ],
          resetCredits: { availableCount: 1 },
        });
        const redeem = (creditId: string) =>
          client["provider.consumeResetCredit"]({ ...account, creditId });
        expect(yield* Effect.isFailure(redeem("credit-test"))).toBe(true);
        expect(yield* Effect.isFailure(redeem("different"))).toBe(true);
        expect(yield* redeem("credit-test")).toEqual({ outcome: "alreadyRedeemed" });
        const native = yield* launch(
          "fixture",
          instanceId,
          "native",
          {
            id: "reasoningEffort",
            value: "high",
          },
          projectHistory,
        );
        const target = { threadId: native.threadId };
        const waitForRequest = () =>
          client["orchestration.subscribeThread"](target).pipe(
            Stream.takeUntil((item) =>
              item.kind === "snapshot"
                ? item.projection.runtimeRequests.some((r) => r.status === "pending")
                : item.kind === "event" &&
                  item.event.type === "runtime-request.updated" &&
                  item.event.payload.status === "pending",
            ),
            Stream.runDrain,
          );
        yield* waitForRequest();
        const edit = yield* client["orchestration.getThreadProjection"](target);
        expect(edit.providerTurns).toContainEqual(
          expect.objectContaining({
            runAttemptId: edit.runs.at(-1)?.activeAttemptId,
            status: "running",
          }),
        );
        expect(edit.turnItems.find((item) => item.type === "approval_request")).toMatchObject({
          requestKind: "file-change",
          prompt: expect.stringMatching(/old\.rs.*new\.rs/),
        });
        yield* dispatch({
          ...target,
          type: "runtime-request.respond",
          commandId: CommandId.make("accept-native-edit"),
          requestId: edit.runtimeRequests.find((r) => r.status === "pending")!.id,
          decision: "accept",
        });
        yield* waitForRequest();
        const pendingNative = yield* client["orchestration.getThreadProjection"](target);
        const prompt = pendingNative.runtimeRequests.find((r) => r.status === "pending")!;
        const mode = {
          type: "thread.runtime-mode.set",
          ...target,
          commandId: CommandId.make("workspace-edit"),
          runtimeMode: "auto-accept-edits",
        } as const;
        expect(yield* Effect.isFailure(dispatch(mode))).toBe(true);
        expect(pendingNative.turnItems.filter((i) => i.type === "dynamic_tool")).toMatchObject([
          {
            toolName: "mcp__docs__show",
            status: "completed",
            input: { page: 1 },
            output: { text: "ok" },
          },
        ]);
        expect(pendingNative.turnItems.find((i) => i.type === "file_change")).toMatchObject({
          operation: "move",
          fileName: "new.rs",
          changes: [{ oldPath: "old.rs" }],
        });
        const command = pendingNative.turnItems.find((item) => item.type === "command_execution")!;
        expect(command).toMatchObject({ input: "echo running", status: "running" });
        const output = client["orchestration.subscribeCommandOutput"];
        expect(
          yield* Effect.isFailure(
            Stream.runHead(output({ threadId: first.threadId, itemId: command.id })),
          ),
        ).toBe(true);
        expect(yield* Effect.isFailure(client["provider.auth.logout"](account))).toBe(true);
        const log = () => output({ ...target, itemId: command.id });
        const frames = yield* log().pipe(
          Stream.tap((frame) =>
            frame.running && frame.text === "live"
              ? dispatch({
                  ...target,
                  type: "runtime-request.respond",
                  commandId: CommandId.make("decline-native"),
                  requestId: prompt.id,
                  decision: "decline",
                })
              : Effect.void,
          ),
          Stream.runCollect,
        );
        expect(frames[0]).toMatchObject({ kind: "replace", text: "live", running: true });
        expect(frames.at(-1)).toMatchObject({ truncated: true, running: false });
        expect(frames.at(-1)?.text.endsWith("앞end")).toBe(true);
        expect(frames.at(-1)?.text.includes("�")).toBe(false);
        expect(yield* Stream.runCollect(log())).toEqual([frames.at(-1)]);
        yield* waitForTurn(native.threadId, 1);
        const completed = yield* client["orchestration.getThreadProjection"](target);
        expect(completed.messages[1]?.text).toBe("early declined");
        expect(completed.providerTurns.at(-1)).toMatchObject({
          status: "completed",
          tokenUsage: { usedTokens: 123, maxTokens: 100000 },
          turnTokenUsage: { inputTokens: 100, outputTokens: 23, cachedInputTokens: 10 },
        });
        expect(yield* client["provider.uploadFeedback"]({ ...target, reason: "fixture" })).toEqual({
          feedbackId: "feedback-fixture",
        });
        const report = yield* client["orchestration.getThreadProjection"](target);
        expect(report.subagents).toMatchObject([
          {
            origin: "provider_native",
            prompt: "inspect",
            model: "fixture",
            title: "reviewer",
            status: "completed",
            result: "reviewed",
          },
        ]);
        expect(report.turnItems.filter((item) => item.type === "subagent")).toMatchObject([
          { subagentId: report.subagents[0]?.id, status: "completed", result: "reviewed" },
        ]);
        expect(report.nodes.find((n) => n.id === report.subagents[0]?.parentNodeId)).toMatchObject({
          kind: "root_turn",
          status: "completed",
        });
        expect(report.nodes.find((n) => n.id === report.subagents[0]?.id)).toMatchObject({
          kind: "subagent",
          parentNodeId: report.runs[0]?.rootNodeId,
          status: "completed",
        });
        const appItem = report.turnItems.find((i) => i.type === "dynamic_tool")!;
        const appInfo = mcpAppFromToolItem(appItem)!;
        expect(appInfo).toMatchObject({
          server: "docs",
          tool: "show",
          resourceUri: "ui://docs/page",
          csp: { connectDomains: ["https://docs.test"] },
        });
        const appTarget = { ...target, itemId: appItem.id };
        const appUrl = yield* client["assets.createUrl"]({
          resource: {
            _tag: "attachment",
            attachmentId: appInfo.attachmentId,
            disposition: "inline",
            renderIntent: "mcp-app",
            mcpAppDocumentId: NodeCrypto.randomUUID(),
          },
        });
        const url = httpBaseUrl + appUrl.relativeUrl;
        const assetsHttp = yield* HttpClient.HttpClient;
        expect((yield* assetsHttp.get(url)).status).toBe(404);
        const frame = yield* Effect.promise(
          () =>
            new Promise<{ body: string; policy: string }>((resolve, reject) => {
              NodeHttp.get(
                url,
                { headers: { "sec-fetch-mode": "navigate", "sec-fetch-dest": "iframe" } },
                (response) => {
                  let body = "";
                  response.setEncoding("utf8");
                  response.on("data", (chunk: string) => {
                    body += chunk;
                  });
                  response.on("end", () =>
                    resolve({
                      body,
                      policy: String(response.headers["content-security-policy"] ?? ""),
                    }),
                  );
                  response.on("error", reject);
                },
              ).on("error", reject);
            }),
        );
        expect(frame.policy).toContain("sandbox allow-scripts;");
        expect(frame.policy).not.toContain("*");
        expect(frame.body).toContain(appUrl.mcpAppDocumentProof);
        expect(frame.body).toContain("<p>document</p>");
        expect(yield* client["mcpApps.toolInfo"]({ ...appTarget, name: "view" })).toMatchObject({
          readOnly: true,
          callable: true,
          title: "View",
        });
        expect(
          yield* client["mcpApps.callTool"]({ ...appTarget, name: "view", arguments: {} }),
        ).toEqual({ content: [{ type: "text", text: "view" }] });
        expect(
          yield* Effect.isFailure(
            client["mcpApps.callTool"]({ ...appTarget, name: "hidden", arguments: {} }),
          ),
        ).toBe(true);
        expect(
          (yield* client["mcpApps.readResource"]({ ...appTarget, uri: "ui://docs/second" }))
            .contents,
        ).toMatchObject([{ uri: "ui://docs/second" }]);
        const update = client["mcpApps.updateModelContext"];
        const note = {
          ...appTarget,
          conversationThreadId: target.threadId,
          content: [{ type: "text", text: "current selection" }],
        };
        expect(
          yield* Effect.isFailure(update({ ...note, conversationThreadId: other.threadId })),
        ).toBe(true);
        expect(yield* Effect.isFailure(update({ ...note, content: [{ type: "image" }] }))).toBe(
          true,
        );
        yield* update({ ...note, structuredContent: { page: 1 } });
        yield* update({ ...appTarget, conversationThreadId: target.threadId });
        yield* update(note);
        const usage = client["server.getUsageSummary"];
        const window = {
          sinceDay: UsageDay.make("2000-01-01"),
          untilDay: UsageDay.make("2099-01-01"),
          timeZone: "Asia/Seoul",
        };
        const summary = yield* usage(window);
        expect(summary.buckets).toMatchObject([
          {
            records: 1,
            sessions: 1,
            unpricedTokens: 123,
            totals: {
              uncachedInputTokens: 90,
              cachedInputTokens: 10,
              reasoningTokens: 7,
              outputTokens: 23,
            },
          },
        ]);
        expect((yield* usage({ ...window, ifRevision: summary.revision })).notModified).toBe(true);
        expect(yield* Effect.isFailure(usage({ ...window, timeZone: "unknown/zone" }))).toBe(true);
        yield* client["server.refreshProviders"]({ instanceId, cwd: workspaceRoot });
        yield* client["server.updateSettings"]({
          patch: {
            disabledSkills: ["off", "Project"],
            projectSettingsOverrides: {
              [projectHistory]: { disabledSkills: { project: false, thread: true } },
            },
          },
        });
        const skillChange = {
          ...target,
          type: "thread.tool-overrides.set",
          commandId: CommandId.make("native-tools"),
          toolOverrides: { skills: { project: false, thread: true } },
        } as const;
        yield* dispatch(skillChange);
        // A provider's skills/list is discovery only until a skill is registered in Cadre.
        expect((yield* tools(target)).skills).toEqual([]);
        expect((yield* tools({ projectId })).skills).toEqual([]);
        expect((yield* tools({ projectId: projectHistory })).skills).toEqual([]);
        expect(
          (yield* client["orchestration.getThreadProjection"](target)).thread.toolOverrides,
        ).toEqual(skillChange.toolOverrides);
        yield* dispatch(mode);
        const change = {
          ...followUp,
          ...target,
          commandId: CommandId.make("resume-native"),
          text: "inspect [output](t3-context://v1/terminal/term-1) [again](t3-context://v1/terminal/term-1)",
          context: {
            version: 1,
            records: [
              {
                version: 1,
                kind: "terminal",
                contextId: ComposerContextId.make("term-1"),
                label: "output",
                terminalId: "shell",
                terminalLabel: "Shell",
                lineStart: 7,
                lineEnd: 8,
                text: "한글\n</context><Context.Provider>\nsecret-excluded",
              },
            ],
          } as const,
          messageId: MessageId.make("resume"),
          attachments: [],
          modelSelection: {
            instanceId,
            model: "fixture",
            options: [{ id: "reasoningEffort", value: "low" }],
          },
        };
        expect(yield* Effect.isFailure(dispatch({ ...change, text: "" }))).toBe(true);
        expect(
          (yield* client["orchestration.getThreadProjection"](target)).thread.modelSelection
            .options,
        ).toMatchObject([{ value: "high" }]);
        expect(
          yield* Effect.isFailure(
            dispatch({
              ...change,
              context: {
                ...change.context,
                records: [
                  {
                    version: 1,
                    kind: "file",
                    contextId: ComposerContextId.make("file-1"),
                    label: attachment.name,
                    attachmentId: attachment.id,
                    name: attachment.name,
                    mimeType: attachment.mimeType,
                    sizeBytes: attachment.sizeBytes,
                  },
                ],
              },
            }),
          ),
        ).toBe(true);
        yield* dispatch(change);
        yield* waitForRequest();
        const pending = yield* client["orchestration.getThreadProjection"](target);
        expect(pending.messages.find((m) => m.id === change.messageId)?.context).toEqual(
          change.context,
        );
        const request = pending.runtimeRequests.find((r) => r.status === "pending")!;
        expect(request.kind).toBe("user_input");
        expect(pending.turnItems.filter((i) => i.type === "user_input_request")).toMatchObject([
          { questions: [{ id: "selection" }, { id: "text" }] },
        ]);
        expect(
          yield* Effect.isFailure(
            dispatch({
              ...target,
              type: "thread.user-input.dismiss",
              commandId: CommandId.make("cannot-dismiss-live"),
              requestId: request.id,
            }),
          ),
        ).toBe(true);
        const reply = {
          ...target,
          type: "runtime-request.respond",
          commandId: CommandId.make("answer"),
          requestId: request.id,
        } as const;
        expect(yield* Effect.isFailure(dispatch({ ...reply, decision: "accept" }))).toBe(true);
        expect(yield* Effect.isFailure(dispatch({ ...reply, answers: { foreign: "no" } }))).toBe(
          true,
        );
        const answers = { selection: ["One"], text: "두 번째" };
        yield* dispatch({ ...reply, answers });
        yield* waitForTurn(native.threadId, 2);
        const resumed = yield* client["orchestration.getThreadProjection"](target);
        expect(resumed.messages.at(-1)?.text).toBe("resumed");
        expect(resumed.runtimeRequests.find((r) => r.id === request.id)).toMatchObject({
          status: "resolved",
          answers,
        });
        expect(resumed.thread).toMatchObject({
          runtimeMode: "auto-accept-edits",
          modelSelection: change.modelSelection,
        });
        const planMode = {
          ...target,
          type: "thread.interaction-mode.set",
          interactionMode: "plan",
          commandId: CommandId.make("plan-mode"),
        } as const;
        yield* dispatch(planMode);
        yield* dispatch({
          ...change,
          commandId: CommandId.make("propose"),
          messageId: MessageId.make("propose"),
        });
        yield* waitForTurn(native.threadId, 3);
        const proposed = yield* client["orchestration.getThreadProjection"](target);
        expect(proposed.runs.at(-1)?.status).toBe("completed");
        expect(proposed.messages.at(-1)?.role).toBe("user");
        expect(proposed.turnItems.filter((i) => i.type === "todo_list")).toMatchObject([
          { steps: [{ text: "Inspect", status: "completed" }] },
        ]);
        const plan = proposed.plans.find((p) => p.kind === "proposed_plan")!;
        expect(plan).toMatchObject({ markdown: "# Proposed work", status: "active" });
        const proceed = {
          ...change,
          commandId: CommandId.make("implement"),
          messageId: MessageId.make("implement"),
          sourcePlanRef: { ...target, planId: plan.id },
        };
        expect(yield* Effect.isFailure(dispatch(proceed))).toBe(true);
        yield* dispatch({
          ...planMode,
          interactionMode: "default",
          commandId: CommandId.make("leave-plan"),
        });
        expect(
          yield* Effect.isFailure(
            dispatch({ ...proceed, sourcePlanRef: { threadId, planId: plan.id } }),
          ),
        ).toBe(true);
        yield* dispatch(proceed);
        yield* waitForTurn(native.threadId, 4);
        const done = yield* client["orchestration.getThreadProjection"](target);
        expect(done.messages.at(-1)?.text).toBe("Implemented");
        const prompts = done.runtimeRequests.filter((r) => r.status === "pending");
        expect(prompts).toMatchObject([
          { kind: "user_input", responseCapability: { type: "message" } },
        ]);
        const question = prompts[0]!;
        expect(
          done.turnItems.find(
            (i) => i.type === "user_input_request" && i.requestId === question.id,
          ),
        ).toMatchObject({
          responseMode: "message",
          questions: [
            { id: "0", question: "Report?", options: [{ label: "Short" }, { label: "Long" }] },
            { id: "1", question: "Details?" },
          ],
        });
        const response = {
          ...reply,
          commandId: CommandId.make("answer-async"),
          requestId: question.id,
          answers: { "0": ["Short"], "1": "한글" },
        };
        expect(yield* Effect.isFailure(dispatch({ ...response, answers: { "0": "Short" } }))).toBe(
          true,
        );
        yield* dispatch(response);
        yield* dispatch(response);
        yield* waitForTurn(native.threadId, 5);
        const answered = yield* client["orchestration.getThreadProjection"](target);
        expect(answered.messages.at(-1)?.text).toBe("answers received");
        expect(
          answered.messages.filter((m) => m.id === `async-answer:${question.id}`),
        ).toHaveLength(1);
        expect(answered.runtimeRequests.find((r) => r.id === question.id)).toMatchObject({
          status: "resolved",
          answers: response.answers,
        });
        expect(
          yield* Effect.isFailure(
            dispatch({ ...response, commandId: CommandId.make("expired-async") }),
          ),
        ).toBe(true);
        expect(done.plans.find((p) => p.id === plan.id)?.status).toBe("completed");
        expect(
          yield* Effect.isFailure(
            dispatch({
              ...proceed,
              commandId: CommandId.make("again"),
              messageId: MessageId.make("again"),
            }),
          ),
        ).toBe(true);
        yield* dispatch({
          ...mode,
          commandId: CommandId.make("back-to-supervised"),
          runtimeMode: "approval-required",
        });
        expect((yield* client["provider.auth.logout"](account)).phase).toBe("succeeded");
        const remote = yield* client["provider.auth.start"]({
          ...account,
          methodId: "chatgpt",
          callbackMode: "client",
        });
        const device = Option.getOrThrow(
          yield* auth(account).pipe(
            Stream.filter((event) => event.phase === "waiting"),
            Stream.runHead,
          ),
        );
        expect(device.interaction).toMatchObject({
          type: "deviceCode",
          url: "https://example.invalid/device",
          userCode: "TEST-ONLY",
        });
        const loginConfig = yield* client["server.getConfig"]({});
        expect(JSON.stringify(loginConfig)).not.toContain("TEST-ONLY");
        const signedOut = { status: "warning", auth: { status: "unauthenticated" } };
        expect(loginConfig.providers.find((p) => p.instanceId === instanceId)).toMatchObject(
          signedOut,
        );
        expect(
          (yield* client["provider.auth.cancel"]({ ...account, flowId: remote.flowId! })).phase,
        ).toBe("cancelled");
        expect(Option.getOrThrow(yield* Stream.runHead(auth(account))).interaction).toBeNull();
        expect(
          (yield* client["server.getConfig"]({})).providers.find(
            (p) => p.instanceId === instanceId,
          ),
        ).toMatchObject(signedOut);
      }
      const denied = yield* launch("multi-turn", second, "bad-option", {
        id: "mode",
        value: "bypass",
      });
      yield* waitForTurn(denied.threadId, 1);
      const blocked = yield* client["orchestration.getThreadProjection"]({
        threadId: denied.threadId,
      });
      expect(blocked.runs[0]?.status).toBe("failed");
      expect(blocked.messages.filter((m) => m.role === "assistant")).toHaveLength(0);
      const providers = yield* client["server.listAcpRegistryProviders"](scope);
      expect(providers.providers[0]?.current).toEqual({
        apiType: "openai",
        baseUrl: "https://example.invalid",
      });
      const configure = client["server.setAcpRegistryProvider"];
      const disable = client["server.disableAcpRegistryProvider"];
      const settings = {
        ...scope,
        providerId: "custom",
        apiType: "openai",
        baseUrl: "https://example.invalid",
        headers: { Authorization: "fixture" },
      };
      expect(yield* Effect.isFailure(configure({ ...settings, apiType: "unknown" }))).toBe(true);
      expect(
        yield* Effect.isFailure(
          configure({ ...settings, baseUrl: "https://user:pass@example.invalid" }),
        ),
      ).toBe(true);
      expect(yield* Effect.isFailure(disable({ ...scope, providerId: "required" }))).toBe(true);
      expect(yield* configure(settings)).toEqual({ configured: true });
      expect(yield* disable({ ...scope, providerId: "custom" })).toEqual({ disabled: true });
      expect(yield* client["server.logoutAcpRegistry"]({ instanceId: second })).toEqual({
        loggedOut: true,
      });
      yield* dispatch({
        type: "run.interrupt",
        commandId: CommandId.make("stop"),
        threadId: long.threadId,
        runId,
      });
    } else {
      expect(yield* forceStop({ threadId: long.threadId, runId })).toMatchObject({
        outcome: "releasing",
        sharedWithThreadIds: [],
      });
    }
    const stopped = yield* client["orchestration.getThreadProjection"]({ threadId: long.threadId });
    expect(stopped.runs[0]?.status).toBe("interrupted");
    expect(stopped.messages[1]?.streaming).toBe(false);
    expect(stopped.messages[1]?.text.startsWith(base!.text + delta.chunk)).toBe(true);
    if (discover) {
      const dynamicId = ProviderInstanceId.make("addedAtRuntime");
      const instance = {
        driver: ProviderDriverKind.make("acpRegistry"),
        displayName: "Local fixture",
        enabled: true,
        environment: [{ name: "CADRE_FIXTURE", value: "from-provider", sensitive: false }],
        config: {
          source: "local",
          commandPath: NodePath.join(home, supportsPty ? "agy" : "agy.exe"),
          commandArgs: supportsPty ? ["acp"] : ["-e", reasoningAgent],
        },
      };
      const create = { operation: "create", instanceId: dynamicId, instance } as const;
      const persist = client["server.updateSettings"];
      expect(
        yield* Effect.isFailure(
          persist({
            patch: {},
            providerInstanceMutation: {
              ...create,
              instance: {
                ...instance,
                config: { commandPath: HostProcess.ExecutablePath.defaultValue() },
              },
            },
          }),
        ),
      ).toBe(true);
      const saved = yield* persist({ patch: {}, providerInstanceMutation: create });
      expect(saved.providerInstances[dynamicId]).toMatchObject(instance);
      if (supportsPty) {
        const key = { threadId, terminalId: "provider-env" };
        const old = yield* client["terminal.open"]({ ...key, cwd: home });
        const current = yield* client["terminal.open"]({
          ...key,
          cwd: home,
          providerInstanceId: dynamicId,
          env: { CADRE_FIXTURE: "from-request" },
        });
        expect(current.pid).not.toBe(old.pid);
        const output = yield* client["terminal.attach"](key).pipe(
          Stream.tap((item) =>
            item.type === "snapshot"
              ? client["terminal.write"]({
                  ...key,
                  data: "printf 'value=%s\\n' \"$CADRE_FIXTURE\"; exit\r",
                })
              : Effect.void,
          ),
          Stream.takeUntil((item) => item.type === "exited"),
          Stream.runCollect,
        );
        expect(output.map((item) => (item.type === "output" ? item.data : "")).join("")).toContain(
          "value=from-provider",
        );
        yield* client["terminal.close"]({ ...key, deleteHistory: true });
      }
      expect(
        yield* Effect.isFailure(persist({ patch: {}, providerInstanceMutation: create })),
      ).toBe(true);
      const catalog = yield* client["server.refreshProviders"]({
        instanceId: dynamicId,
        refreshModels: true,
      });
      expect(catalog.providers.find((p) => p.instanceId === dynamicId)).toMatchObject({
        displayName: "Local fixture",
        models: [{ slug: "multi-turn" }],
      });
      const browser = { instanceId: dynamicId };
      yield* client["provider.auth.start"]({ ...browser, methodId: "browser" });
      const challenge = Option.getOrThrow(
        yield* auth(browser).pipe(
          Stream.filter((state) => state.interaction?.type === "browser"),
          Stream.runHead,
        ),
      );
      const action = (yield* client["server.getConfig"]({})).providers.find(
        (p) => p.instanceId === dynamicId,
      )?.auth.action;
      expect(action).toMatchObject({
        elicitationId: challenge.interaction?.id,
        url: "https://example.invalid/consent",
      });
      const accept = (elicitationId: string) =>
        client["server.acceptAcpRegistryUrlAuth"]({ ...browser, elicitationId });
      expect(yield* accept("stale")).toEqual({ accepted: false });
      expect(yield* accept(action!.elicitationId)).toEqual({ accepted: true });
      expect(yield* accept(action!.elicitationId)).toEqual({ accepted: false });
      expect(
        Option.getOrThrow(
          yield* auth(browser).pipe(
            Stream.filter((state) => ["succeeded", "failed"].includes(state.phase)),
            Stream.runHead,
          ),
        ).phase,
      ).toBe("succeeded");
      const newThread = yield* launch("multi-turn", dynamicId, "dynamic");
      yield* waitForTurn(newThread.threadId, 1);
      expect(
        (yield* client["orchestration.getThreadProjection"]({
          threadId: newThread.threadId,
        })).messages.at(-1)?.text,
      ).toBe("effort=low");
      yield* persist({
        patch: {},
        providerInstanceMutation: {
          ...create,
          operation: "upsert",
          instance: { ...instance, enabled: false },
        },
      });
      expect(
        (yield* client["server.refreshProviders"]({})).providers.some(
          (p) => p.instanceId === dynamicId,
        ),
      ).toBe(false);
      yield* persist({ patch: {}, providerInstanceMutation: { ...create, operation: "upsert" } });
      const removed = yield* persist({
        patch: {},
        providerInstanceMutation: { operation: "remove", instanceId: dynamicId },
      });
      expect(removed.providerInstances[dynamicId]).toBeUndefined();
      if (supportsPty) {
        const claude = ProviderInstanceId.make("localClaude");
        const command = NodePath.join(home, "fixture-claude");
        NodeFS.writeFileSync(
          command,
          `#!${HostProcess.ExecutablePath.defaultValue()}
const readline=require("node:readline");
const reply=(value)=>console.log(JSON.stringify(value));
readline.createInterface({input:process.stdin}).on("line",(line)=>{
  const frame=JSON.parse(line);
  if(frame.type==="control_request"){
    const response=frame.request.subtype==="initialize"?{models:[
      {value:"default",displayName:"Default"},
      {value:"sonnet",displayName:"Sonnet",supportsEffort:true,supportedEffortLevels:["low","high","high"]},
      {value:"custom-opus",displayName:"Opus"}
    ]}:{};
    reply({type:"control_response",response:{request_id:frame.request_id,subtype:"success",response}});
  }
  if(frame.type==="user"&&frame.message.content.some(block=>block.text==="wait-for-steering")){
    return reply({type:"assistant",message:{content:[{type:"text",text:"before"}]}});
  }
  if(frame.type==="user"&&frame.message.content[0]?.text?.startsWith("redirect")){
    if(!frame.uuid || !process.argv.includes("--replay-user-messages") || frame.message.content[1]?.source?.media_type!=="image/png")throw Error("Invalid redirect");
    reply({type:"user",session_id:frame.session_id,isReplay:true,uuid:"unrelated"});
    reply({type:"result",subtype:"success",result:"before"});
    reply({...frame,isReplay:true});
    return reply({type:"result",subtype:"success",result:"after"});
  }
  if(frame.type==="user")reply({type:"system",subtype:"task_started",task_id:"child",task_type:"local_agent",description:"fixture"});
  if(frame.request?.subtype==="stop_task" && frame.request.task_id==="child"){
    reply({type:"system",subtype:"task_notification",task_id:"child",status:"stopped"});
    reply({type:"result",subtype:"success",result:process.env.CADRE_AUTH_TEST==="private-test-token" && process.argv.includes("custom-opus")?"claude-ready":"invalid"});\n  }
});`,
          { mode: 0o700 },
        );
        const stored = yield* persist({
          patch: {},
          providerInstanceMutation: {
            operation: "create",
            instanceId: claude,
            instance: {
              driver: ProviderDriverKind.make("claudeAgent"),
              config: {
                binaryPath: command,
                customModels: [{ slug: "custom-opus" }, { slug: "gateway" }],
              },
              environment: [
                { name: "CADRE_AUTH_TEST", sensitive: true, value: "private-test-token" },
              ],
            },
          },
        });
        expect(stored.providerInstances[claude]?.environment?.[0]).toMatchObject({
          value: "",
          valueRedacted: true,
        });
        const refreshedClaude = yield* client["server.refreshProviders"]({
          instanceId: claude,
          refreshModels: true,
        });
        const claudeModels = refreshedClaude.providers.find((v) => v.instanceId === claude)?.models;
        expect(claudeModels?.map((model) => model.slug)).toEqual([
          "default",
          "sonnet",
          "custom-opus",
          "gateway",
        ]);
        expect(
          claudeModels?.find((model) => model.slug === "sonnet")?.capabilities?.optionDescriptors,
        ).toMatchObject([
          {
            id: "effort",
            role: "reasoning",
            options: [{ id: "default" }, { id: "low" }, { id: "high" }],
          },
        ]);
        yield* verifySteering(claude, "custom-opus", true);
        const created = yield* launch("custom-opus", claude, "managed-claude");
        const task = yield* client["orchestration.subscribeThread"]({
          threadId: created.threadId,
        }).pipe(
          Stream.map((item) =>
            item.kind === "snapshot"
              ? item.projection.subagents.at(-1)
              : item.kind === "event" && item.event.type === "subagent.updated"
                ? item.event.payload
                : undefined,
          ),
          Stream.filter((task) => task?.status === "running"),
          Stream.runHead,
          Effect.map(Option.getOrThrow),
        );
        if (!task?.runId) throw new Error("Missing owning run");
        const stop = {
          type: "subagent.stop",
          commandId: CommandId.make("stop-claude-child"),
          threadId: created.threadId,
          runId: task.runId,
          subagentId: task.id,
        } as const;
        expect(yield* Effect.isFailure(dispatch({ ...stop, threadId }))).toBe(true);
        const stopped = yield* dispatch(stop);
        expect(yield* dispatch(stop)).toEqual(stopped);
        yield* waitForTurn(created.threadId, 1);
        const claudeView = yield* client["orchestration.getThreadProjection"]({
          threadId: created.threadId,
        });
        expect(claudeView.messages.at(-1)?.text).toBe("claude-ready");
        expect(claudeView.subagents.at(-1)?.status).toBe("cancelled");
        expect(claudeView.subagents.at(-1)?.workflow).toBeUndefined();
        yield* persist({
          patch: {},
          providerInstanceMutation: { operation: "remove", instanceId: claude },
        });
      }
      const target = { instanceId: dynamicId };
      const managedAccount = {
        driver: ProviderDriverKind.make("codex"),
        displayName: "Work",
        enabled: true,
        config: { enabled: true, setupMode: "managed" },
      };
      yield* persist({ patch: { providerInstances: { [dynamicId]: managedAccount } } });
      expect(
        yield* Effect.isFailure(
          persist({
            patch: {
              providerInstances: {
                [dynamicId]: { ...managedAccount, enabled: false },
                [ProviderInstanceId.make("invalid")]: {
                  ...managedAccount,
                  config: { ...managedAccount.config, homePath: "/private/foreign" },
                },
              },
            },
          }),
        ),
      ).toBe(true);
      const pending = (yield* client["server.getConfig"]({})).providers.find(
        (row) => row.instanceId === dynamicId,
      );
      expect(pending).toMatchObject({
        installed: false,
        setup: { canInstall: true, canAuthenticate: true },
      });
      expect(
        Option.getOrThrow(yield* Stream.runHead(client["provider.install.subscribe"](target))),
      ).toMatchObject({
        driver: "codex",
        phase: "idle",
        canRemove: false,
        installedVersion: null,
      });
      expect(
        Option.getOrThrow(yield* Stream.runHead(client["provider.auth.subscribe"](target))).phase,
      ).toBe("idle");
      expect(
        yield* Effect.isFailure(
          client["provider.install.cancel"]({ ...target, operationId: "stale" }),
        ),
      ).toBe(true);
      yield* persist({ patch: {}, providerInstanceMutation: { operation: "remove", ...target } });
      expect(yield* Effect.isFailure(launch("unavailable"))).toBe(true);
      return;
    }
    const failed = yield* launch("unavailable");
    yield* waitForTurn(failed.threadId, 1);
    const broken = yield* client["orchestration.getThreadProjection"]({
      threadId: failed.threadId,
    });
    expect(broken.runs[0]?.status).toBe("failed");
    expect(broken.turnItems.at(-1)?.type).toBe("error");
  });
}

// This contract test runs only against the explicitly selected Rust build.
for (const mode of ["readonly", "manual", "discovery", "git", "checkpoint", "queue"] as const) {
  const editable = mode !== "readonly";
  const discover = mode === "discovery";
  const gitMode = mode === "git";
  const checkpoint = mode === "checkpoint";
  it.live.skipIf(!binary || ((gitMode || checkpoint) && !supportsGit))(
    mode === "queue"
      ? "orders queued prompts, pauses on interruption and resumes explicitly"
      : checkpoint
        ? "captures an interrupted turn without moving HEAD or changing staged files"
        : gitMode
          ? "manages worktrees, cloned projects and GitHub activity in an isolated checkout"
          : discover
            ? "discovers ACP models over the config stream and runs only available models"
            : editable
              ? "persists and streams isolated thread edits over the Cadre protocol"
              : "serves snapshots and denies writes in a read-only Rust session",
    () =>
      Effect.gen(function* () {
        const home = yield* Effect.acquireRelease(
          Effect.sync(() =>
            NodeFS.mkdtempDisposableSync(NodePath.join(NodeOS.tmpdir(), "cadre-rust-server-")),
          ),
          (dir) => Effect.sync(() => dir.remove()),
        );
        const cadreHome = NodePath.join(home.path, ".cadre");
        const dir = NodePath.join(cadreHome, "data");
        NodeFS.mkdirSync(dir, { recursive: true });
        const file = NodePath.join(dir, "statev2.sqlite");
        seedSnapshot(file);
        const agents = NodePath.join(home.path, "agents.json");
        const nativeCli = NodePath.join(home.path, "codex.cjs");
        const acpCli = NodePath.join(home.path, supportsPty ? "agy" : "agy.exe");
        if (discover) {
          if (supportsPty) {
            NodeFS.writeFileSync(
              acpCli,
              `#!${HostProcess.ExecutablePath.defaultValue()}\n${reasoningAgent}`,
              { mode: 0o700 },
            );
          } else {
            NodeFS.copyFileSync(HostProcess.ExecutablePath.defaultValue(), acpCli);
          }
        }
        if (discover && supportsPty)
          NodeFS.writeFileSync(
            nativeCli,
            `#!${HostProcess.ExecutablePath.defaultValue()}\n${codexAgent}`,
            { mode: 0o700 },
          );
        if (discover)
          NodeFS.writeFileSync(
            agents,
            JSON.stringify([
              {
                command: acpCli,
                instanceId: "secondAgent",
                args: supportsPty ? ["acp"] : ["-e", reasoningAgent],
                models: ["multi-turn"],
                auth: true,
                manageSessions: true,
              },
              ...(supportsPty
                ? [
                    {
                      instanceId: "native",
                      driver: "codex",
                      command: nativeCli,
                      auth: true,
                      allowWorkspaceWrite: true,
                      allowFullAccess: true,
                    },
                  ]
                : []),
            ]),
          );
        const mcp = NodePath.join(home.path, "agent-tools.json");
        NodeFS.writeFileSync(
          mcp,
          JSON.stringify({
            mcpServers: {
              docs: {
                allowImport: true,
                icon: "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
                transport: { type: "http", url: "https://example.invalid/mcp" },
              },
            },
            projectSettingsOverrides: {
              "git-project": { mcpServers: { docs: { enabled: false } } },
              "new-local": {
                mcpServers: {
                  docs: { enabled: false },
                  local: {
                    transport: {
                      type: "stdio",
                      command: HostProcess.ExecutablePath.defaultValue(),
                      args: ["--version"],
                    },
                  },
                },
              },
            },
          }),
        );
        const before = NodeFS.readFileSync(file);
        const secret = NodeCrypto.randomBytes(32).toString("hex");
        const bootstrapSecret = NodeCrypto.randomBytes(32).toString("hex");
        const credential = discover
          ? NodeCrypto.createHmac("sha256", bootstrapSecret)
              .update(
                "t3-desktop-bootstrap:" + Math.floor((yield* Clock.currentTimeMillis) / 43200000),
              )
              .digest("hex")
          : NodeCrypto.randomBytes(32).toString("hex");
        yield* Effect.scoped(
          Effect.gen(function* () {
            const child = yield* Effect.acquireRelease(
              Effect.sync(() => {
                const proc = NodeChildProcess.spawn(
                  binary!,
                  [
                    "--home-dir",
                    cadreHome,
                    "--bootstrap-stdin",
                    ...(editable
                      ? [
                          "--editable",
                          ...(discover ? ["--agent-requests"] : []),
                          ...(supportsGit
                            ? [
                                "--editor",
                                "vscode=" + editorFixture(home.path),
                                "--git-command",
                                gitFixture(home.path),
                                "--git-write",
                                ...(checkpoint ? ["--checkpoints"] : []),
                                "--clone-root",
                                home.path,
                                "--git-publish",
                                "--file-write",
                                "--github-issues-write",
                                "--github-reviews-write",
                                "--github-repositories-write",
                                "--github-cli",
                                githubFixture(home.path),
                              ]
                            : []),
                          ...(supportsPty ? ["--terminal-shell", "/bin/sh"] : []),
                          "--acp-command",
                          HostProcess.ExecutablePath.defaultValue(),
                          "--acp-arg",
                          replayScript,
                          "--acp-mcp-config",
                          mcp,
                          "--acp-instance",
                          "devReplay",
                          ...(discover
                            ? ["--acp-auth", "--manage-providers", "--acp-config", agents]
                            : [
                                "--acp-model",
                                "multi-turn",
                                "--acp-model",
                                "bench-stream",
                                "--acp-model",
                                "unavailable",
                                ...(mode === "queue" ? ["--acp-model", "approval"] : []),
                              ]),
                        ]
                      : []),
                  ],
                  {
                    stdio: ["pipe", "pipe", "inherit"],
                    env: {
                      HOME: home.path,
                      PATH: "/usr/bin:/bin",
                      LANG: "en_US.UTF-8",
                      ...(discover
                        ? {
                            GIT_AUTHOR_NAME: "Cadre Test",
                            GIT_AUTHOR_EMAIL: "test@example.invalid",
                          }
                        : {}),
                    },
                  },
                );
                const closed = new Promise<void>((resolve) => proc.once("close", () => resolve()));
                const launch = new Promise<string>((resolve, reject) => {
                  proc.once("error", reject);
                  proc.once("exit", () => reject(new Error("Rust server exited before startup")));
                  NodeReadline.createInterface({ input: proc.stdout }).once("line", resolve);
                });
                return { proc, closed, launch };
              }),
              ({ proc, closed }) =>
                Effect.promise(() => {
                  proc.kill("SIGINT");
                  return closed;
                }),
            );
            child.proc.stdin.end(
              JSON.stringify({
                desktopBootstrapToken: credential,
                ...(discover ? { desktopBootstrapSecret: bootstrapSecret } : {}),
                desktopReadinessSecret: secret,
              }) + "\n",
            );
            const line = yield* Effect.promise(() => child.launch);
            const { origin: httpBaseUrl, environmentId } = decodeLaunch(line);
            const httpClient = yield* HttpClient.HttpClient;
            const challenge = "cadre-한글";
            const proof = yield* httpClient.get(
              httpBaseUrl +
                "/.well-known/t3/desktop-readiness?challenge=" +
                encodeURIComponent(challenge),
            );
            expect(yield* proof.text).toBe(
              NodeCrypto.createHmac("sha256", secret)
                .update("t3-desktop-readiness:" + challenge)
                .digest("hex"),
            );
            expect((yield* httpClient.get(httpBaseUrl + "/api/orchestration/shell")).status).toBe(
              401,
            );
            const run = Effect.gen(function* () {
              const descriptor = yield* fetchRemoteEnvironmentDescriptor({ httpBaseUrl });
              expect(descriptor.environmentId).toBe(environmentId);
              expect(descriptor.capabilities.accessTokenRenewal).toBe(true);
              expect(String(descriptor.orchestrationProtocolVersion)).toBe(
                ORCHESTRATION_PROTOCOL_VERSION_TEXT,
              );
              const bootstrap = { httpBaseUrl, credential };
              expect(
                yield* Effect.isFailure(
                  bootstrapRemoteBearerSession({ ...bootstrap, scopes: ["orchestration:operate"] }),
                ),
              ).toBe(true);
              const bearerToken = (yield* bootstrapRemoteBearerSession(bootstrap)).access_token;
              if (discover) {
                const other = yield* bootstrapRemoteBearerSession({
                  ...bootstrap,
                  scopes: AuthStandardClientScopes,
                });
                expect(other.access_token).not.toBe(bearerToken);
                expect(
                  yield* Effect.isFailure(
                    bootstrapRemoteBearerSession({ ...bootstrap, credential: secret }),
                  ),
                ).toBe(true);
                const browser = yield* httpClient.post(httpBaseUrl + "/api/auth/browser-session", {
                  body: yield* HttpBody.json({ credential }),
                });
                expect(browser.status).toBe(200);
                const cookie = browser.headers["set-cookie"]!;
                expect(cookie).toContain("HttpOnly");
                const readSession = (authorization?: string) =>
                  httpClient
                    .get(httpBaseUrl + "/api/auth/session", {
                      headers: {
                        cookie: cookie.split(";")[0]!,
                        ...(authorization ? { authorization } : {}),
                      },
                    })
                    .pipe(Effect.flatMap((r) => r.json));
                expect(yield* readSession()).toMatchObject({
                  authenticated: true,
                  sessionMethod: "browser-session-cookie",
                });
                const rejected = yield* readSession("Bearer invalid");
                expect(rejected).toMatchObject({ authenticated: false });
              } else {
                expect(yield* Effect.isFailure(bootstrapRemoteBearerSession(bootstrap))).toBe(true);
              }
              const session = yield* fetchRemoteSessionState({ httpBaseUrl, bearerToken });
              expect(session.permissions).toEqual(
                editable
                  ? [
                      "orchestration:read",
                      "settings:write",
                      "orchestration:operate",
                      ...(supportsGit
                        ? ["filesystem:read", "filesystem:write", "source-control:write"]
                        : []),
                      ...(discover ? ["providers:manage"] : []),
                      ...(supportsPty ? ["terminal:read", "terminal:operate"] : []),
                      "preview:operate",
                      "environment:maintain",
                      "diagnostics:read",
                      "access:read",
                      "access:write",
                    ]
                  : ["orchestration:read"],
              );
              const http = yield* makeEnvironmentHttpApiGroupClient(httpBaseUrl, "orchestration");
              const shell = yield* http.shellSnapshot({
                headers: {
                  authorization: "Bearer " + bearerToken,
                  "x-t3-orchestration-protocol": ORCHESTRATION_PROTOCOL_VERSION_TEXT,
                },
                query: {},
              });
              if (!("projects" in shell)) throw new Error("Expected an initial snapshot");
              expect(shell.snapshotSequence).toBe(9);
              expect(shell.projects[0]?.trackedFolders?.[0]?.path).toBe("/extra");
              expect(shell.threads.map((t) => t.id).sort()).toEqual(["other", v2ThreadId]);
              expect(shell.threads.find((t) => t.id === v2ThreadId)).toMatchObject({
                status: "completed",
                latestRunId: "r1",
                latestRunCompletedAt: DateTime.makeUnsafe("2026-01-01T00:00:10.000Z"),
                latestUserMessageAt: DateTime.makeUnsafe("2026-01-01T00:00:00.000Z"),
                latestUserAuthoredMessageAt: DateTime.makeUnsafe("2026-01-01T00:00:00.000Z"),
                visibleItemCount: 4,
                handoffBlocked: true,
                hasActionableProposedPlan: true,
              });
              expect(shell.threads.find((t) => t.id === "other")).toMatchObject({
                status: "running",
                activeRunId: "r3",
                activityRunStartedAt: DateTime.makeUnsafe("2026-01-01T00:02:01.000Z"),
                pendingRuntimeRequest: { id: "q1", kind: "user_input", blocking: false },
              });
              expect(JSON.stringify(shell)).not.toMatch(/private (prompt|question)/);
              const url = appendOrchestrationProtocol(
                yield* resolveRemoteWebSocketConnectionUrl({
                  httpBaseUrl,
                  bearerToken,
                  wsBaseUrl: httpBaseUrl.replace("http:", "ws:"),
                }),
              );
              const layer = RpcClient.layerProtocolSocket({
                retryTransientErrors: false,
                retryPolicy: Schedule.recurs(0),
              }).pipe(
                Layer.provide(RpcSerialization.layerJson),
                Layer.provide(Socket.layerWebSocket(url)),
                Layer.provide(Socket.layerWebSocketConstructorGlobal),
              );
              const context = yield* Layer.build(layer);
              const client = yield* makeWsRpcProtocolClient.pipe(Effect.provide(context));
              expect((yield* client["server.probe"]({})).serverTime).toBeDefined();
              expect((yield* client["server.getConfig"]({})).environment.environmentId).toBe(
                environmentId,
              );
              expect(
                Option.getOrThrow(yield* Stream.runHead(client.subscribeServerConfig({}))).type,
              ).toBe("snapshot");
              const lifecycle = yield* client
                .subscribeServerLifecycle({})
                .pipe(Stream.take(2), Stream.runCollect);
              expect(lifecycle.map((e) => e.type)).toEqual(["welcome", "ready"]);
              if (mode === "queue") {
                yield* verifyQueue(client, home.path);
                yield* verifySchedules(client, httpBaseUrl);
                yield* verifyAgentChats(client, home.path);
                return url;
              }
              if (checkpoint) {
                yield* verifyCheckpoints(client, home.path);
                return url;
              }
              if (gitMode) {
                yield* verifyGit(client, home.path, httpBaseUrl, bearerToken);
                return url;
              }
              if (editable) yield* verifyAccess(client, httpBaseUrl, bearerToken, discover);
              else
                expect(
                  yield* Effect.isFailure(Stream.runHead(client.subscribeAuthAccess({}))),
                ).toBe(true);
              const widgets = () =>
                Stream.runHead(client["homeWidgets.subscribe"]({})).pipe(
                  Effect.map((value) => Option.getOrThrow(value).widgets),
                );
              const widget = (yield* widgets())[0]!;
              const taps = {
                id: widget.id,
                items: [{ element: 0, item: 0, text: "read", done: true }],
                counters: [
                  { element: 1, label: "pages", value: 7 },
                  { element: 1, label: "pages", value: 8 },
                ],
              };
              const edit = client["homeWidgets.applyEdits"];
              const remove = client["homeWidgets.delete"];
              if (editable) {
                expect((yield* edit(taps)).applied).toBe(2);
                expect(
                  (yield* edit({
                    id: widget.id,
                    items: [{ element: 0, item: 0, text: "renamed", done: false }],
                    counters: [],
                  })).applied,
                ).toBe(0);
                expect((yield* widgets())[0]?.elements).toMatchObject([
                  { items: [{ done: true }] },
                  { value: 8 },
                ]);
                yield* remove({ id: widget.id });
                expect(yield* widgets()).toEqual([]);
              } else {
                expect(yield* Effect.isFailure(edit(taps))).toBe(true);
                expect(yield* Effect.isFailure(remove({ id: widget.id }))).toBe(true);
              }
              yield* verifyPreview(client, editable);
              yield* verifyDiagnostics(client, editable, child.proc.pid!, httpBaseUrl, bearerToken);
              yield* verifySettings(client, editable);
              const snapshot = Option.getOrThrow(
                yield* Stream.runHead(client["orchestration.subscribeShell"]({})),
              );
              expect(snapshot.kind === "snapshot" && snapshot.snapshot.threads).toEqual(
                shell.threads,
              );
              const archive = yield* client["orchestration.getArchivedShellSnapshot"]({});
              expect(archive.threads.map((t) => t.id)).toEqual(["archive"]);
              const input = {
                threadIds: [
                  v2ThreadId,
                  ThreadId.make("archive"),
                  ThreadId.make("deleted"),
                  ThreadId.make("missing"),
                ],
              };
              const titles = yield* client["orchestration.getThreadTitles"](input);
              expect(Object.keys(titles).sort()).toEqual(["archive", v2ThreadId]);
              const metadata = yield* client["orchestration.getThreadLinkMetadata"](input);
              expect(metadata[v2ThreadId]?.projectId).toBe(v2Project.id);
              const worktree = yield* client["orchestration.getWorktreeThreadIds"]({
                worktreePath: "/work/a",
              });
              expect([...worktree.threadIds].sort()).toEqual(["archive", v2ThreadId]);
              const threadId = ThreadId.make("archive");
              const headers = {
                authorization: "Bearer " + bearerToken,
                "x-t3-orchestration-protocol": ORCHESTRATION_PROTOCOL_VERSION_TEXT,
              } as const;
              const detail = yield* http.threadSnapshot({ headers, params: { threadId } });
              expect(detail.projection.messages[0]?.text).toBe("저장된 대화");
              const bounded = yield* http.threadBoundedSnapshot({
                headers,
                params: { threadId },
                query: {},
              });
              expect(bounded.projection.visibleTurnItems).toEqual(
                detail.projection.visibleTurnItems,
              );
              const transcript = yield* http.threadTranscript({ headers, params: { threadId } });
              expect(transcript.items[0]?.item).toMatchObject({
                type: "user_message",
                text: "저장된 대화",
              });
              const item = transcript.items[0]!;
              const single = yield* client["orchestration.getTurnItem"]({
                threadId,
                itemId: item.sourceItemId,
              });
              expect(single.item).toEqual(item.item);
              const slice = yield* client["orchestration.getThreadProjection"]({
                threadId,
                fields: ["messages"],
              });
              expect(slice.messages).toEqual(detail.projection.messages);
              expect(slice.turnItems).toEqual([]);
              expect(
                yield* Effect.isFailure(
                  client["orchestration.getThreadProjection"]({
                    threadId: ThreadId.make("deleted"),
                  }),
                ),
              ).toBe(true);
              const dispatch = client["orchestration.dispatchCommand"];
              const rename = {
                type: "thread.metadata.update",
                threadId,
                commandId: CommandId.make("rename-1"),
                title: "변경한 제목",
              } as const;
              const projects = yield* makeEnvironmentHttpApiGroupClient(httpBaseUrl, "projects");
              const projectId = ProjectId.make("new-local");
              const createProject = {
                type: "project.create",
                projectId,
                commandId: CommandId.make("add-local"),
                title: "로컬",
                workspaceRoot: home.path,
              } as const;
              const projectHeaders = { authorization: headers.authorization };
              expect((yield* projects.snapshot({ headers: projectHeaders })).projects[0]?.id).toBe(
                v2Project.id,
              );
              if (!editable) {
                expect(
                  Option.getOrThrow(yield* Stream.runHead(client["workflows.counts"]({}))),
                ).toMatchObject({ active: 0, total: 0, needsYou: 0 });
                expect(
                  yield* Effect.isFailure(
                    client["workflows.start"]({ name: "flow", requestId: "blocked" }),
                  ),
                ).toBe(true);
                expect(
                  yield* Effect.isFailure(
                    client["workflows.saveDefinition"]({ name: "flow", source: "{}" }),
                  ),
                ).toBe(true);

                expect(
                  Option.getOrThrow(yield* Stream.runHead(client["scheduledTasks.subscribe"]({})))
                    .tasks,
                ).toEqual([]);
                expect(
                  yield* Effect.isFailure(
                    client["scheduledTasks.delete"]({ id: ScheduledTaskId.make("blocked") }),
                  ),
                ).toBe(true);
                expect(yield* Effect.isFailure(client["projects.ensureScratch"]({}))).toBe(true);
                expect(
                  yield* Effect.isFailure(client["projects.createNew"]({ name: "blocked" })),
                ).toBe(true);
                expect(
                  yield* Effect.isFailure(
                    client["projects.readFile"]({ cwd: home.path, relativePath: "secret" }),
                  ),
                ).toBe(true);
                expect(
                  yield* Effect.isFailure(
                    client["projects.writeFile"]({
                      cwd: home.path,
                      relativePath: "secret",
                      contents: "bad",
                    }),
                  ),
                ).toBe(true);
                expect(
                  yield* Effect.isFailure(
                    Stream.runCollect(
                      client["git.runStackedAction"]({
                        cwd: home.path,
                        actionId: "denied",
                        action: "commit_push_pr",
                      }),
                    ),
                  ),
                ).toBe(true);
                expect((yield* client["server.refreshProviders"]({})).providers).toEqual([]);
                expect(
                  yield* Effect.isFailure(
                    client["provider.auth.start"]({
                      instanceId: ProviderInstanceId.make("devReplay"),
                    }),
                  ),
                ).toBe(true);
                expect(yield* Effect.isFailure(client["vcs.init"]({ cwd: home.path }))).toBe(true);
                expect(
                  yield* Effect.isFailure(client["review.getDiffPreview"]({ cwd: home.path })),
                ).toBe(true);
                expect(NodeFS.existsSync(NodePath.join(home.path, ".git"))).toBe(false);
                expect(
                  yield* Effect.isFailure(
                    client["terminal.open"]({ threadId, terminalId: "denied", cwd: home.path }),
                  ),
                ).toBe(true);
                expect(
                  yield* Effect.isFailure(Stream.runHead(client.subscribeTerminalMetadata({}))),
                ).toBe(true);
                expect(
                  yield* Effect.isFailure(
                    projects.mutate({ headers: projectHeaders, payload: createProject }),
                  ),
                ).toBe(true);
                expect(yield* Effect.isFailure(dispatch(rename))).toBe(true);
                expect(
                  (yield* client["orchestration.getThreadProjection"]({ threadId })).thread.title,
                ).toBe(v2Projection.thread.title);
                return url;
              }
              const events = yield* client["orchestration.subscribeThread"]({ threadId }).pipe(
                Stream.take(2),
                Stream.tap((entry) =>
                  Effect.gen(function* () {
                    if (entry.kind === "snapshot") {
                      expect(entry.projection).toEqual(detail.projection);
                      const accepted = yield* dispatch(rename);
                      expect(accepted.sequence).toBe(12);
                      expect(yield* dispatch(rename)).toEqual(accepted);
                      expect(yield* Effect.isFailure(dispatch({ ...rename, title: "충돌" }))).toBe(
                        true,
                      );
                    }
                  }),
                ),
                Stream.runCollect,
              );
              expect(Array.from(events)[1]).toMatchObject({
                kind: "event",
                sequence: 12,
                event: { type: "thread.metadata-updated", payload: { title: rename.title } },
              });
              const updates = yield* client["orchestration.subscribeShell"]({}).pipe(
                Stream.take(2),
                Stream.tap((entry) =>
                  entry.kind === "snapshot"
                    ? dispatch({
                        type: "thread.unarchive",
                        threadId,
                        commandId: CommandId.make("restore"),
                      })
                    : Effect.void,
                ),
                Stream.runCollect,
              );
              expect(Array.from(updates)[1]).toMatchObject({
                kind: "thread.updated",
                location: "active",
                sequence: 13,
                thread: { title: rename.title, archivedAt: null },
              });
              expect((yield* client["orchestration.getArchivedShellSnapshot"]({})).threads).toEqual(
                [],
              );
              expect(
                (yield* client["orchestration.getThreadTitles"]({ threadIds: [threadId] }))[
                  threadId
                ],
              ).toBe(rename.title);
              yield* dispatch({
                type: "thread.archive",
                threadId,
                commandId: CommandId.make("archive"),
              });
              const createdId = ThreadId.make("new-thread");
              yield* dispatch({
                type: "thread.create",
                threadId: createdId,
                commandId: CommandId.make("create"),
                projectId: v2Project.id,
                createdBy: "user",
                creationSource: "web",
                title: "새 대화",
                modelSelection: v2Projection.thread.modelSelection,
                runtimeMode: "full-access",
                interactionMode: "default",
                branch: null,
                worktreePath: null,
              });
              expect(
                (yield* client["orchestration.getThreadProjection"]({ threadId: createdId })).thread
                  .title,
              ).toBe("새 대화");
              const projectChanges = yield* client["orchestration.subscribeShell"]({}).pipe(
                Stream.take(2),
                Stream.tap((entry) =>
                  entry.kind === "snapshot"
                    ? projects.mutate({ headers: projectHeaders, payload: createProject })
                    : Effect.void,
                ),
                Stream.runCollect,
              );
              expect(Array.from(projectChanges)[1]).toMatchObject({
                kind: "project.updated",
                sequence: 16,
                project: { id: projectId, title: "로컬" },
              });
              const changed = yield* client["projects.mutate"]({
                type: "project.update",
                projectId,
                commandId: CommandId.make("edit-local"),
                title: "작업 폴더",
                defaultModelSelection: {
                  instanceId: ProviderInstanceId.make("devReplay"),
                  model: "bench-stream",
                },
                defaultThreadEnvMode: "worktree",
                projectIcon: { kind: "monogram", text: "케드", color: "teal" },
                ...(supportsPty
                  ? {
                      scripts: [
                        {
                          id: "build",
                          name: "Build",
                          icon: "build" as const,
                          command: "echo build",
                          runOnWorktreeCreate: false,
                          stopOnSettle: true,
                        },
                      ],
                    }
                  : {}),
                pinned: true,
                trackFolders: [{ name: "추가", path: dir }],
              });
              expect(changed.trackedFolders?.[0]?.name).toBe("추가");
              expect(changed.defaultThreadEnvMode).toBe("worktree");
              expect(
                (yield* client["server.getConfig"]({})).settings.projectSettingsOverrides[
                  projectId
                ],
              ).toMatchObject({
                defaultModelSelection: changed.defaultModelSelection,
                defaultThreadEnvMode: "worktree",
              });
              expect(changed.defaultModelSelection?.model).toBe("bench-stream");
              expect(changed.projectIcon).toEqual({
                kind: "monogram",
                text: "케드",
                color: "teal",
              });
              if (supportsPty) expect(changed.scripts[0]?.stopOnSettle).toBe(true);
              expect(
                yield* Effect.isFailure(
                  client["projects.mutate"]({
                    type: "project.update",
                    projectId,
                    commandId: CommandId.make("too-long-icon"),
                    projectIcon: { kind: "monogram", text: "세글자", color: "blue" },
                  }),
                ),
              ).toBe(true);
              expect(
                (yield* projects.snapshot({ headers: projectHeaders })).projects.find(
                  (p) => p.id === projectId,
                ),
              ).toEqual(changed);
              const untracked = yield* client["projects.mutate"]({
                type: "project.update",
                projectId,
                commandId: CommandId.make("remove-folder"),
                projectIcon: null,
                defaultThreadEnvMode: null,
                defaultModelSelection: null,
                ...(supportsPty ? { scripts: [] } : {}),
                untrackFolders: [changed.trackedFolders![0]!.path],
                pinned: false,
              });
              expect(untracked.trackedFolders).toEqual([]);
              expect(untracked.pinnedAt).toBeNull();
              expect(untracked.projectIcon).toBeNull();
              expect(untracked.defaultThreadEnvMode).toBeNull();
              expect(untracked.defaultModelSelection).toBeNull();
              expect(untracked.scripts).toEqual([]);
              expect(NodeFS.existsSync(dir)).toBe(true);
              yield* verifyProvider(client, home.path, projectId, discover, httpBaseUrl);
              if (supportsGit) yield* verifyManagedProjects(client, cadreHome, discover);
              if (discover) return url;
              if (supportsPty) yield* verifyTerminal(client, home.path);

              return url;
            });
            const used = yield* Effect.scoped(run);
            const replay = new WebSocket(used);
            expect(
              yield* Effect.promise(
                () =>
                  new Promise<boolean>((resolve) => {
                    replay.onopen = () => {
                      replay.close();
                      resolve(true);
                    };
                    replay.onerror = () => resolve(false);
                  }),
              ),
            ).toBe(false);
          }),
        );
        expect(NodeFS.readFileSync(file)).toEqual(before);
        const workspace = NodePath.join(dir, "workspace.sqlite");
        expect(NodeFS.existsSync(workspace)).toBe(editable);
        if (editable) {
          using saved = new NodeSqlite.DatabaseSync(workspace, { readOnly: true });
          if (!gitMode && !checkpoint && mode !== "queue")
            expect(
              saved
                .prepare(
                  "SELECT title FROM orchestration_v2_projection_threads WHERE thread_id='archive'",
                )
                .get()?.title,
            ).toBe("변경한 제목");
          expect(
            saved.prepare("SELECT count(*) AS n FROM orchestration_v2_command_receipts").get()?.n,
          ).toBe(
            mode === "queue"
              ? 21
              : checkpoint
                ? 7
                : gitMode
                  ? 17
                  : 26 +
                    (discover ? 24 : 0) +
                    (discover && supportsPty ? 32 : 0) +
                    (supportsGit ? 1 : 0),
          );
          expect(
            saved.prepare("SELECT last_sequence FROM orchestration_v2_projection_metadata").get()
              ?.last_sequence,
          ).toBe(
            saved
              .prepare(
                "SELECT MAX(sequence) AS seq FROM orchestration_events WHERE aggregate_kind='thread'",
              )
              .get()?.seq,
          );
          expect(saved.prepare("SELECT COUNT(*) AS n FROM cadre_acp_active").get()?.n).toBe(0);
        }
      }).pipe(Effect.scoped, Effect.provide(layerRemoteHttpClient(fetch))),
    gitMode ? 20_000 : 10_000,
  );
}
