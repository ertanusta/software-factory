// Makes invisible/direction-changing characters in untrusted text visible (e.g. U+202E → ⟦U+202E⟧).
// Coverage (same class as the server's `permissions::is_hidden_char`): Default_Ignorable_Code_Point (variation
// selectors, tag characters …), Cf (zero width, bidi, BOM …), line/paragraph separators, blank-looking
// filler letters and control characters other than \n/\t. Only exception: a single U+FE0F right after an Extended_Pictographic emoji base (not after a digit/#/*).
const HIDDEN = /[\p{Default_Ignorable_Code_Point}\p{Cf}\p{Zl}\p{Zp}\u2800\u3164\u115F\u1160\uFFA0]|(?![\n\t])\p{Cc}/u
const EMOJI_BASE = /\p{Extended_Pictographic}/u

export interface RevealPart { text: string; hidden: boolean }

const escape = (ch: string) => `⟦U+${ch.codePointAt(0)!.toString(16).toUpperCase().padStart(4, '0')}⟧`

/** Splits text into parts: invisible characters become `hidden` parts as escape sequences */
export function revealInvisible(s: string): RevealPart[] {
  const out: RevealPart[] = []
  let buf = ''
  let prev = ''
  for (const ch of s) {
    const emojiPresentation = ch === '\uFE0F' && prev !== '\uFE0F' && EMOJI_BASE.test(prev)
    prev = ch
    if (HIDDEN.test(ch) && !emojiPresentation) {
      if (buf) { out.push({ text: buf, hidden: false }); buf = '' }
      out.push({ text: escape(ch), hidden: true })
    } else {
      buf += ch
    }
  }
  if (buf) out.push({ text: buf, hidden: false })
  return out
}

/** Plain text version (for attributes like title) */
export const revealInvisibleText = (s: string) => revealInvisible(s).map(p => p.text).join('')
