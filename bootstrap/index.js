'use strict';
const { MessageChannel } = require('node:worker_threads');
const native = require('./matrix_native.node');
// A referenced libuv handle keeps Node alive; no timer or JS HTTP processing.
const lifecycle = new MessageChannel();
lifecycle.port1.on('message', () => {});
process.once('SIGTERM', () => native.stop());
process.once('SIGINT', () => native.stop());
native.start(process.env.AWS_LAMBDA_HTTP_ENDPOINT || '127.0.0.1:3000').then(
  () => { lifecycle.port1.close(); lifecycle.port2.close(); },
  () => {
    console.error('native server startup/serve failed');
    lifecycle.port1.close(); lifecycle.port2.close();
    process.exitCode = 1;
  }
);
