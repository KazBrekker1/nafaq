// Main sections, in tab-bar order. `index` is the printed key number shown in
// the tab bar and the header crumb.
export interface NavTab {
  to: string;
  label: string;
  icon: string;
  index: string;
}

export const NAV_TABS: readonly NavTab[] = [
  { to: "/", label: "Home", icon: "i-lucide-house", index: "01" },
  { to: "/contacts", label: "Contacts", icon: "i-lucide-users", index: "02" },
  { to: "/messages", label: "Messages", icon: "i-lucide-messages-square", index: "03" },
  { to: "/settings", label: "Settings", icon: "i-lucide-sliders-horizontal", index: "04" },
];

export function navTabFor(path: string): NavTab | undefined {
  return NAV_TABS.find(tab => tab.to === path);
}
