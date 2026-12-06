const assert=require('node:assert/strict'); const fs=require('node:fs');
const ts=require('../web/node_modules/typescript');const vm=require('node:vm');
const code=ts.transpileModule(fs.readFileSync(require('node:path').join(__dirname,'../web/src/upstream-api/conversions.ts'),'utf8'),{compilerOptions:{module:ts.ModuleKind.CommonJS}}).outputText;
const exportsObject={};vm.runInNewContext(code,{exports:exportsObject});const {toUpstreamNote}=exportsObject;
const note={id:3,note_type:0,content:'中文',is_archived:false,is_recycle:false,is_share:false,is_top:true,is_reviewed:false,share_password:'',share_encrypted_url:null,share_expiry_millis:null,share_max_view:null,share_view_count:null,metadata:null,account_id:2,sort_order:0,created_at_millis:1000,updated_at_millis:2000};
const result=toUpstreamNote({note,attachments:[],references:[{note_id:4,content:"引用"}],referenced_by:[],comment_count:2,history_count:7,tags:[{id:8,name:"中文标签",icon:"",parent:0,sort_order:0}],can_edit:false,is_internal_shared:true});
assert.equal(result.createdAt.getTime(),1000); assert.equal(result.updatedAt.getTime(),2000); assert.equal(result.type,0); assert.equal(result._count.comments,2); assert.equal(result._count.histories,7); assert.equal(result.references[0].toNoteId,4); assert.equal(result.metadata,null);
assert.equal(result.tags[0].tag.name,"中文标签");assert.equal(result.canEdit,false);assert.equal(result.isInternalShared,true);
console.log('upstream real DTO/date/reference/count conversion passed');
