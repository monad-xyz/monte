'use strict';

// Checks that PR_TITLE is a Conventional Commit title (see AGENTS.md) whose
// scopes are all listed in topics.cjs. Run by .github/workflows/pr-title.yml.

const {unknownScopes} = require('./topics.cjs');

const GUIDE = 'docs/checklists/choosing-a-commit-scope.md';
const TYPES = 'feat|fix|docs|test|refactor|chore|perf|ci|build|revert';
// Conventional Commits 1.0.0, including several scopes as in
// `fix(strategy,post-trade): ...`, plus GitHub's own `Revert "..."`.
const TITLE = new RegExp(`^(?:${TYPES})(?:\\(([A-Za-z0-9][A-Za-z0-9_./,-]*)\\))?!?: \\S.*$`);
const GITHUB_REVERT = /^Revert "[^\r\n]+"(?:\s*\(#\d+\))?$/;

// What is wrong with the title, or null if it is valid.
function titleError(title) {
  if (/[\r\n]/.test(title)) {
    return 'The PR title contains a newline.';
  }
  if (GITHUB_REVERT.test(title)) {
    return null;
  }
  const match = TITLE.exec(title);
  if (!match) {
    return [
      'PR titles must follow Conventional Commits (see AGENTS.md):',
      '  type(optional-scope): concise summary',
      '',
      `Allowed types: ${TYPES.replaceAll('|', ', ')}`,
      'Examples:',
      '  feat(signals): add book imbalance decay',
      '  fix(strategy,post-trade): harden empty-book record invariants',
      '  refactor!: drop deprecated venue config key',
    ].join('\n');
  }
  const unknown = match[1] === undefined ? [] : unknownScopes(match[1]);
  if (unknown.length) {
    return [
      `Unknown scope: ${unknown.map(scope => JSON.stringify(scope)).join(', ')}`,
      '',
      `Choose a scope from ${GUIDE}, or leave it out.`,
      'To add one, follow "Add a scope" in that guide, in this PR.',
    ].join('\n');
  }
  return null;
}

if (require.main === module) {
  const title = process.env.PR_TITLE || '';
  const error = titleError(title);
  if (error) {
    console.error(`${error}\n\nReceived: ${JSON.stringify(title)}`);
    process.exitCode = 1;
  } else {
    console.log(`Valid PR title: ${title}`);
  }
}

module.exports = {titleError};
