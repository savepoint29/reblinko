const assert=require('node:assert/strict'),fs=require('node:fs'),vm=require('node:vm'),ts=require('../web/node_modules/typescript');
const md={};vm.runInNewContext(ts.transpileModule(fs.readFileSync('web/src/upstream-api/catalog-markdown.ts','utf8'),{compilerOptions:{module:ts.ModuleKind.CommonJS}}).outputText,{exports:md,require:()=>({resourceCatalogPath:value=>/^\/api\/(file|s3file|storage)\//.test(value)?value:undefined})});
(async()=>{const [{unified},{default:parse},{default:rehype},{default:raw}]=await Promise.all([import('../web/node_modules/unified/index.js'),import('../web/node_modules/remark-parse/index.js'),import('../web/node_modules/remark-rehype/index.js'),import('../web/node_modules/rehype-raw/index.js')]);
 const path='/api/storage/r2/中文%20#报告.pdf';
 const processor=unified().use(parse).use(md.preserveCatalogImagePaths).use(rehype).use(raw);
 const tree=await processor.run(processor.parse(`![image][asset]\n\n[download][asset]\n\n[asset]: <${path}>`));
 const pending=[tree];let count=0;
 assert.equal(typeof md.catalogPathFromProperties,'function','HAST property reader must support rehypeRaw normalization');
 while(pending.length){const node=pending.pop();if(['a','img'].includes(node.tagName)){assert.equal(md.catalogPathFromProperties(node.properties),path);count++;}if(node.children)pending.push(...node.children);}
 assert.equal(count,2);console.log('Actual remark/rehypeRaw reference image/link properties preserve exact catalog identity');
})().catch(e=>{console.error(e);process.exitCode=1});
