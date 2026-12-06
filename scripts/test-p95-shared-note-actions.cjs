const assert = require('node:assert/strict');
const fs = require('node:fs');
const ts = require('../web/node_modules/typescript');
const vm = require('node:vm');
const root = require('node:path').join(__dirname,'../web/src/upstream/components');
const source = fs.readFileSync(root+'/BlinkoRightClickMenu/index.tsx','utf8');
const ast = ts.createSourceFile('actions.tsx',source,ts.ScriptTarget.Latest,true,ts.ScriptKind.TSX);
const policy = ast.statements.find(node=>ts.isFunctionDeclaration(node)&&node.name.text==='noteInteractionPermissions');
assert.ok(policy);
const js = ts.transpileModule(policy.getText(ast),{compilerOptions:{module:ts.ModuleKind.CommonJS,target:ts.ScriptTarget.ES2022}}).outputText;
const sandbox={exports:{}};vm.runInNewContext(js,sandbox);
const permissions=sandbox.exports.noteInteractionPermissions;
function check(note,id,edit,owner){const actual=permissions(note,id);assert.equal(actual.canEdit,edit);assert.equal(actual.ownerActions,owner);}
check({accountId:1,canEdit:true},'1',true,true);
check({accountId:1,canEdit:true,isInternalShared:true},'1',true,true); // A shared owner keeps their actions.
check({accountId:1,canEdit:true,isInternalShared:true},'2',true,false); // Editable recipient may edit only.
check({accountId:1,canEdit:false,isInternalShared:true},'2',false,false);
check({accountId:1,canEdit:false},'1',false,false);
check({accountId:1},'2',false,false);
check({accountId:1},'',false,false);
check(undefined,'1',false,false);
for(const name of ['ShowEditTimeModel','handleMultiSelect','handleSelectAll','handleTop','handlePublic','handleArchived','handleTrash','handleDelete','ConvertItemFunction']) {
 const start=source.indexOf('const '+name+' =');assert.ok(start>=0);
 const prefix=source.slice(start,start+500);assert.ok(prefix.includes('if (!selectedPermissions().ownerActions) return;'),name+' must guard dispatch');
}
assert.ok(source.includes("mode === 'edit' && !selectedPermissions().canEdit"));
assert.ok(source.includes('.filter(note => noteInteractionPermissions(note, RootStore.Get(UserStore).id).ownerActions)'));
const card=fs.readFileSync(root+'/BlinkoCard/index.tsx','utf8');
assert.ok(card.includes('if (!isPc && !isShareMode && permissions.ownerActions)'));
const editor=fs.readFileSync(root+'/BlinkoEditor/index.tsx','utf8');
assert.ok(editor.includes('allowAttachmentChanges={allowAttachmentChanges}'));
assert.ok(editor.includes('...(allowAttachmentChanges ? {attachments:'));
assert.ok(editor.includes("props.mode==='edit' && !noteInteractionPermissions"));
const common=fs.readFileSync(root+'/Common/Editor/index.tsx','utf8');
assert.ok(common.includes('{allowAttachmentChanges && <UploadButtons'));
assert.ok(common.includes('{allowAttachmentChanges && <ResourceReferenceButton'));
assert.ok(common.includes('disabled: !allowAttachmentChanges'));
assert.ok(fs.readFileSync(root+'/Common/Editor/editorStore.tsx','utf8').includes('if (!this.allowAttachmentChanges)'));
console.log('P9.5 owner/shared-editor/read-only permission matrix and action/upload guard evidence passed');
