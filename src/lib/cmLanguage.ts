import { LanguageDescription } from '@codemirror/language';
import { languages } from '@codemirror/language-data';

// 常见 dotfile / 无扩展名文件，language-data 自带的匹配覆盖不到，这里补一层映射
const BY_NAME: Record<string, string> = {
  '.bashrc': 'Shell',
  '.bash_profile': 'Shell',
  '.bash_login': 'Shell',
  '.bash_logout': 'Shell',
  '.bash_aliases': 'Shell',
  '.profile': 'Shell',
  '.kshrc': 'Shell',
  '.mkshrc': 'Shell',
  '.zshrc': 'Shell',
  '.zprofile': 'Shell',
  '.zshenv': 'Shell',
  '.zlogin': 'Shell',
  '.zlogout': 'Shell',
  '.env': 'Shell',
  '.gitconfig': 'Properties files',
  '.gitmodules': 'Properties files',
  '.npmrc': 'Properties files',
  '.editorconfig': 'Properties files',
  '.inputrc': 'Properties files',
  '.yarnrc': 'Properties files',
  '.prettierrc': 'JSON',
  '.babelrc': 'JSON',
  '.eslintrc': 'JSON',
  'gemfile': 'Ruby',
  'rakefile': 'Ruby',
  'vagrantfile': 'Ruby',
  'brewfile': 'Ruby',
  'cmakelists.txt': 'CMake',
};

const BY_EXT: Record<string, string> = {
  conf: 'Properties files',
  cfg: 'Properties files',
  service: 'Properties files',
  timer: 'Properties files',
  socket: 'Properties files',
  mount: 'Properties files',
  desktop: 'Properties files',
  env: 'Shell',
  zsh: 'Shell',
  ksh: 'Shell',
};

function byName(name: string): LanguageDescription | null {
  return LanguageDescription.matchLanguageName(languages, name, false);
}

/// 预览与编辑器共用同一套语言识别，避免两边高亮语言不一致
export function languageDescFor(path: string): LanguageDescription | null {
  const file = path.split('/').pop() || path;
  const direct = LanguageDescription.matchFilename(languages, file);
  if (direct) return direct;

  const lower = file.toLowerCase();
  const named = BY_NAME[lower];
  if (named) return byName(named);
  if (lower.startsWith('.env.')) return byName('Shell');
  if (lower.startsWith('dockerfile.') || lower === 'containerfile' || lower.endsWith('.containerfile')) {
    return byName('Dockerfile');
  }
  const dot = lower.lastIndexOf('.');
  if (dot > 0) {
    const mapped = BY_EXT[lower.slice(dot + 1)];
    if (mapped) return byName(mapped);
  }
  return null;
}