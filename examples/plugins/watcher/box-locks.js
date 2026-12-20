// Example hostpulse-watcher plugin for tag "box-locks".
// Copy this file to the watcher --plugin-dir to render "box-locks" data on host cards.

export const tag = "box-locks";
export const title = "Box Locks";
export const order = 10;

function modeTone(mode) {
  if (mode === "exclusive" || mode === "owner") return "warning";
  if (mode === "drained" || mode === "offline") return "critical";
  if (mode === "shared") return "good";
  return "muted";
}

export function render(container, data, ctx) {
  const { el, badge, meter, showTip, hideTip } = ctx.ui;
  const slots = Array.isArray(data && data.slots) ? data.slots : [];
  const busyCount = slots.filter((s) => s && s.state === "busy").length;
  const queued = Number(data && data.queued) || 0;

  const summary = el("div", "hp-row");
  summary.append(badge(String((data && data.mode) || "unknown"), modeTone(data && data.mode)));
  if (data && data.class) summary.append(el("span", "muted", String(data.class)));
  if (Array.isArray(data && data.tags)) {
    for (const t of data.tags) summary.append(badge(String(t), "accent"));
  }
  const counts = el("span", "muted", `${busyCount}/${slots.length} busy` + (queued > 0 ? ` · ${queued} queued` : ""));
  counts.style.marginLeft = "auto";
  summary.append(counts);

  const list = el("div", "hp-list");
  list.style.marginTop = "6px";

  for (const slot of slots) {
    const busy = slot && slot.state === "busy";
    const row = el("div", "hp-row");
    const slotNum = el("span", "hp-mono muted", `#${slot && slot.id != null ? slot.id : "?"}`);
    const state = badge(busy ? "busy" : "free", busy ? "accent" : "good");
    row.append(slotNum, state);

    if (busy) {
      const label = [slot.job, slot.label || slot.agent].filter(Boolean).join(" · ");
      const text = el("span", null, label || "active");
      text.style.overflow = "hidden";
      text.style.textOverflow = "ellipsis";
      text.style.whiteSpace = "nowrap";
      row.append(text);

      if (slot.ends) {
        const ends = el("span", "hp-mono muted", `ends ${slot.ends}`);
        ends.style.marginLeft = "auto";
        row.append(ends);
      }

      row.addEventListener("mousemove", (ev) => {
        const rows = [[ctx.colors.cpu, `Slot ${slot.id}`, slot.job || "busy"]];
        if (slot.agent) rows.push([null, "Agent", String(slot.agent)]);
        if (slot.label) rows.push([null, "Label", String(slot.label)]);
        if (slot.since) rows.push([null, "Since", String(slot.since)]);
        if (slot.ends) rows.push([null, "Ends", String(slot.ends)]);
        showTip(ev.clientX, ev.clientY, rows);
      });
      row.addEventListener("mouseleave", hideTip);
    }
    list.append(row);
  }

  const children = [summary];
  if (slots.length > 0) {
    const util = (busyCount / slots.length) * 100;
    children.push(meter(util, util >= 100 ? "warning" : "accent"));
    children.push(list);
  }

  container.replaceChildren(...children);
}
