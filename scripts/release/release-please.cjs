'use strict';

// Runs release-please as release-please-action v5.0.2 does (publish merged
// releases, then update the Release PR), with the "manual-major" versioning
// strategy from versioning.cjs, which the action cannot load.
//
// Needs RELEASE_PLEASE_TOKEN and GITHUB_REPOSITORY; writes release_created,
// tag_name, and sha to GITHUB_OUTPUT for the repository root package.

const fs = require('node:fs');
const {GitHub, Manifest, VERSION} = require('release-please');
const {registerManualMajor} = require('./versioning.cjs');

registerManualMajor();

const CONFIG_FILE = 'release-please-config.json';
const MANIFEST_FILE = '.release-please-manifest.json';

function setOutput(key, value) {
  fs.appendFileSync(process.env.GITHUB_OUTPUT, `${key}=${value}\n`);
}

async function main() {
  const token = process.env.RELEASE_PLEASE_TOKEN;
  if (!token) {
    throw new Error('RELEASE_PLEASE_TOKEN is not set');
  }
  const [owner, repo] = (process.env.GITHUB_REPOSITORY || '').split('/');
  console.log(`release-please ${VERSION}`);
  const github = await GitHub.create({owner, repo, token});
  const manifest = () =>
    Manifest.fromManifest(github, github.repository.defaultBranch, CONFIG_FILE, MANIFEST_FILE);

  const releases = (await (await manifest()).createReleases()).filter(Boolean);
  const root = releases.find(release => (release.path || '.') === '.');
  setOutput('release_created', root ? 'true' : 'false');
  if (root) {
    console.log(`created release ${root.tagName} at ${root.sha}`);
    setOutput('tag_name', root.tagName);
    setOutput('sha', root.sha);
  }

  const pullRequests = (await (await manifest()).createPullRequests()).filter(Boolean);
  for (const pullRequest of pullRequests) {
    console.log(`Release PR #${pullRequest.number}: ${pullRequest.title}`);
  }
}

main().catch(err => {
  console.error(`release-please failed: ${err.stack || err}`);
  process.exitCode = 1;
});
