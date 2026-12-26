'use strict';

const assert = require('node:assert/strict');
const {spawnSync} = require('node:child_process');
const path = require('node:path');
const test = require('node:test');
const {titleError} = require('./check-pr-title.cjs');

test('accepts Conventional Commit titles with listed scopes', () => {
  for (const title of [
    'fix(segments): upload a segment replaced during its own upload',
    'feat(okx): a venue scope comes from its docs page',
    'fix(strategy,post_trade): several scopes, one in an older spelling',
    'feat(univ3)!: a breaking change',
    'refactor!: no scope',
    'test: no scope',
    'chore(main): release 0.2.0',
    'Revert "feat(oss): any title (#12)"',
    'Revert "feat(oss): any title" (#13)',
  ]) {
    assert.equal(titleError(title), null, title);
  }
});

test('rejects a scope that is not listed, wherever it comes', () => {
  assert.match(titleError('fix(sync): x'), /^Unknown scope: "sync"\n/);
  assert.match(titleError('fix(signals,sync,oss): x'), /^Unknown scope: "sync", "oss"\n/);
  assert.match(titleError('fix(signals,): x'), /^Unknown scope: ""\n/);
  assert.match(titleError('fix(research): x'), /^Unknown scope: "research"\n/);
  assert.match(titleError('fix(README): x'), /^Unknown scope: "readme"\n/);
});

test('rejects titles that are not Conventional Commits', () => {
  for (const title of [
    '',
    'Fix the upload',
    'feature(signals): x',
    'fix(signals):x',
    'fix(signals): ',
    'fix(): x',
    'fix(signals, venues): x',
  ]) {
    assert.match(titleError(title), /must follow Conventional Commits/, title);
  }
  assert.match(titleError('fix: x\ny'), /newline/);
});

test('the command reads PR_TITLE and fails on a bad one', () => {
  const run = title =>
    spawnSync(process.execPath, [path.join(__dirname, 'check-pr-title.cjs')], {
      env: {...process.env, PR_TITLE: title},
      encoding: 'utf8',
    });
  assert.equal(run('fix(segments): x').status, 0);
  const failed = run('fix(sync): x');
  assert.equal(failed.status, 1);
  assert.match(failed.stderr, /choosing-a-commit-scope\.md[^]*Received: "fix\(sync\): x"/);
});
