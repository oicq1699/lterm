// 由 CI 调用：按标签区间生成发布说明，GitHub Release 正文与 latest.json 的 notes 共用。
// 发布提交按约定写成 "chore(release): 0.10.0；要点一；要点二"，直接取要点作为「本次变化」；
// 标签顶端不是发布提交时，退回列出区间内的提交标题（跳过发布提交本身）。
// 用法：node scripts/release-notes.mjs <tag> <outFile>
import { execFileSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';

const [tag, outFile] = process.argv.slice(2);
if (!tag || !outFile) {
  console.error('用法: node scripts/release-notes.mjs <tag> <outFile>');
  process.exit(1);
}

const git = (...args) => execFileSync('git', args, { encoding: 'utf8' }).trim();
const repo = process.env.GITHUB_REPOSITORY || 'oicq1699/lterm';
const server = process.env.GITHUB_SERVER_URL || 'https://github.com';

let prev = '';
try {
  prev = git('describe', '--tags', '--abbrev=0', `${tag}^`);
} catch {
  // 首个标签没有可比对的上一个标签
}

const range = prev ? [`${prev}..${tag}`] : [tag];
const subjects = git('log', '--no-merges', '--format=%s', ...range).split('\n').filter(Boolean);
const isRelease = (s) => /^chore\(release\):/.test(s);

// 标签顶端就是本次发布提交时，提交标题里的分号清单即人工整理的更新要点
const releaseTip = subjects[0]?.match(/^chore\(release\):\s*\S+?[；;]\s*(.+)$/);
const bullets = releaseTip
  ? releaseTip[1].split(/[；;]/).map((s) => s.trim()).filter(Boolean)
  : subjects.filter((s) => !isRelease(s));

if (bullets.length === 0) bullets.push('细节见下方提交记录');

const lines = [
  '本次变化',
  '',
  ...bullets.map((b) => `- ${b}`),
  '',
  prev
    ? `完整变更: ${server}/${repo}/compare/${prev}...${tag}`
    : `全部提交: ${server}/${repo}/commits/${tag}`,
];
writeFileSync(outFile, `${lines.join('\n')}\n`);
