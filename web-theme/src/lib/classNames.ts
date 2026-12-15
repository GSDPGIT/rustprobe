export function cn(...classes: (string | false | null | undefined)[]): string {
  let out = ""
  for (const token of classes) {
    if (token) out += out ? " " + token : token
  }
  return out
}
