export function cn(...classes: (string | false | null | undefined)[]): string {
  let out = ""
  for (let i = 0; i < classes.length; i++) {
    const c = classes[i]
    if (c) out = out ? `${out} ${c}` : c
  }
  return out
}
