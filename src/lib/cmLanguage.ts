import { LanguageDescription } from '@codemirror/language';
import { languages } from '@codemirror/language-data';

/// 预览与编辑器共用同一套语言识别，避免两边高亮语言不一致
export function languageDescFor(path: string): LanguageDescription | null {
  const file = path.split('/').pop() || path;
  return LanguageDescription.matchFilename(languages, file);
}