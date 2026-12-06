const {chromium}=require(process.env.BLINKO_PLAYWRIGHT_MODULE||require('node:path').resolve(__dirname,'../../../../web/node_modules/playwright'));
const fs=require('node:fs'),http=require('node:http');
(async()=>{
 const grant=JSON.parse(fs.readFileSync(process.argv[2],'utf8'));
 const server=http.createServer((req,res)=>{res.setHeader('Content-Type','text/html');res.end('<!doctype html><title>Direct upload fixture</title>');});
 await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
 const browser=await chromium.launch({executablePath:process.env.BLINKO_CHROMIUM_PATH||'/usr/bin/chromium',headless:true,args:['--no-sandbox']});
 try{
  const page=await browser.newPage();await page.goto(`http://127.0.0.1:${server.address().port}`);
  const result=await page.evaluate(async g=>{
   try{const file=new File(['data'],'历史%25.txt',{type:'text/plain'});const response=await fetch(g.upload_url,{method:'PUT',headers:g.headers,body:file,credentials:'omit'});return response.status;}catch{return 0;}
  },grant);
  if(result!==200)throw new Error(`browser direct PUT returned ${result}`);
  process.stdout.write('Chromium cross-origin File PUT passed\n');
 }finally{await browser.close();await new Promise(resolve=>server.close(resolve));}
})().catch(()=>{process.stderr.write('Chromium direct upload fixture failed\n');process.exit(1);});
