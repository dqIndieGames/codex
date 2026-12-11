"""使用正式 exe 验证清屏标题保留展示版本；输入快捷键，直接读取真实终端。"""
import json
from pathlib import Path
import re
import subprocess
import sys
import time
from _local3_hidden_console import HiddenConsole

binary, root = str(Path(sys.argv[1]).resolve(strict=True)), Path(sys.argv[2]).resolve()
root.mkdir(parents=True, exist_ok=True)
version = subprocess.check_output([binary, '--version'],text=True,timeout=5).strip().split()[-1]
assert version == sys.argv[3] + '-local3'
help_text = subprocess.check_output([binary, '--help'],text=True,timeout=5)
assert '--account <NAME>' in help_text
results=[]
for mode in ('inline','default'):
    home = root/mode; home.mkdir(exist_ok=True)
    (home/'auth.json').write_text(json.dumps({'OPENAI_API_KEY':'sk-clear-header-fixture'}),encoding='utf-8')
    (home/'config.toml').write_text('model="gpt-6-sol"\ncli_auth_credentials_store="file"\n[features]\nremote_models=false\n'+f'[projects.{json.dumps(str(home))}]\ntrust_level="trusted"\n',encoding='utf-8')
    args=[binary,'--dangerously-bypass-hook-trust','--dangerously-bypass-approvals-and-sandbox']
    if mode == 'inline': args.append('--no-alt-screen')
    console=HiddenConsole(args,home)
    try:
        console.wait_text('GPT-6-Sol')
        console.keys([(76,'\x0c',8)])
        time.sleep(.35)
        screen=console.text()
        displayed=re.findall(r'OpenAI Codex\s+\(v([^)]+)\)',screen)
        assert displayed and all(value==version for value in displayed), displayed
        console.screenshot(root/f'{mode}-clear.png')
        (root/f'{mode}-screen.txt').write_text(screen,encoding='utf-8')
        results.append({'mode':mode,'displayed_versions':displayed,'passed':True})
    finally:
        console.close()
(root/'result.json').write_text(json.dumps(results,ensure_ascii=False,indent=2),encoding='utf-8')
print('PASS version/help and Ctrl+L display versions in both terminal modes')
