const { spawn } = require('node:child_process')
delete process.env.ELECTRON_RUN_AS_NODE
const child = spawn(require('electron'), ['.', ...process.argv.slice(2)], { stdio: 'inherit' })
child.on('exit', (code) => process.exit(code ?? 1))
