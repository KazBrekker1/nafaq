// Main sections. `index` is the printed key number shown in the tab bar, the
// phone header crumb and the desktop pane headers.
export interface NavTab {
  to: string;
  label: string;
  icon: string;
  index: string;
}

const HOME: NavTab = { to: "/", label: "Home", icon: "i-lucide-house", index: "01" };
const CONTACTS: NavTab = { to: "/contacts", label: "Contacts", icon: "i-lucide-users", index: "02" };
const MESSAGES: NavTab = { to: "/messages", label: "Messages", icon: "i-lucide-messages-square", index: "03" };
const SETTINGS: NavTab = { to: "/settings", label: "Settings", icon: "i-lucide-sliders-horizontal", index: "04" };

// Phone bottom tab bar order.
export const NAV_TABS: readonly NavTab[] = [HOME, CONTACTS, MESSAGES, SETTINGS];

// Desktop key rail order (docs/design/nafaq-te-desktop.html): Messages sits
// right under Home.
export const RAIL_TABS: readonly NavTab[] = [HOME, MESSAGES, CONTACTS, SETTINGS];

export function navTabFor(path: string): NavTab | undefined {
  return NAV_TABS.find(tab => tab.to === path);
}

// The section a route belongs to: an open DM is part of Messages. /call
// belongs to none, so no rail key is lit during a call.
export function navSectionFor(path: string): NavTab | undefined {
  if (path.startsWith("/dm/") || path.startsWith("/group/")) return MESSAGES;
  return navTabFor(path);
}
