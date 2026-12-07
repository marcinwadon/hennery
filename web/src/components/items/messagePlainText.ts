/** Serialize the already-sanitized Markdown DOM. Keep URLs even when the
 *  destination consumes only text/plain, and keep code without rich styling. */
export function messagePlainText(message: HTMLElement): string {
  return content(message, '\n\n')
}

function content(element: Element, separator = ''): string {
  return Array.from(element.childNodes, text).filter(Boolean).join(separator)
}

function text(node: Node): string {
  if (node.nodeType === Node.TEXT_NODE) {
    // Markdown emits standalone newlines between block elements. Explicit
    // hard and soft line breaks are represented by <br> instead.
    return node.textContent === '\n' ? '' : node.textContent ?? ''
  }
  if (!(node instanceof HTMLElement)) return ''

  switch (node.tagName) {
    case 'A': {
      const link = node as HTMLAnchorElement
      const label = content(link)
      const href = link.getAttribute('href')
      if (!href || href.startsWith('#') || label === link.href) return label
      if (label === href) return link.href
      return label ? `${label} (${link.href})` : link.href
    }
    case 'BR': return '\n'
    case 'HR': return '---'
    case 'PRE': return (node.textContent ?? '').replace(/\n$/, '')
    case 'BLOCKQUOTE': return content(node, '\n\n').split('\n').map(line => `> ${line}`).join('\n')
    case 'INPUT': return (node as HTMLInputElement).checked ? '[x] ' : '[ ] '
    case 'OL':
    case 'UL': {
      const start = node.tagName === 'OL' ? (node as HTMLOListElement).start : 1
      const nested = node.parentElement?.tagName === 'LI'
      const list = Array.from(node.children, (item, index) => {
        const bullet = node.tagName === 'OL' ? `${start + index}. ` : '• '
        const body = content(item).replace(/\n+$/, '')
        return bullet + body.replace(/\n(?=[^\n])/g, `\n${' '.repeat(bullet.length)}`)
      }).join('\n')
      return nested ? `\n${list}` : list
    }
    case 'P': return node.parentElement?.tagName === 'LI' ? `${content(node)}\n\n` : content(node)
    case 'TR': return Array.from(node.children, text).join('\t')
    case 'TABLE':
    case 'THEAD':
    case 'TBODY': return content(node, '\n')
    case 'DIV': return content(node, '\n\n')
    default: return content(node)
  }
}
