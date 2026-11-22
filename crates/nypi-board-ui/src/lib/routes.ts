// The board's addresses before D107, mapped to where they live now, so old links and NyPi.app's
// notifications keep working.

/** Where an old address goes, or null when it is a current one. */
export function legacyRedirect(pathname: string, search: string): string | null {
  const q = new URLSearchParams(search);
  const path = pathname.replace(/\/+$/, "") || "/";
  switch (path) {
    case "/chat":
      return "/";
    case "/vault": {
      const goal = q.get("goal");
      return goal ? `/work?tab=goals&goal=${encodeURIComponent(goal)}` : "/brain?tab=vault";
    }
    case "/notes": {
      const p = q.get("path");
      return p ? `/brain?tab=vault&path=${encodeURIComponent(p)}` : "/brain?tab=vault";
    }
    case "/principal":
    case "/activity":
      return "/traces";
    case "/devices":
      return "/health?tab=devices";
    case "/system":
      return "/health?tab=system";
    default:
      return null;
  }
}
