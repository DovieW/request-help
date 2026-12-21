"use strict";
function showTimes(root) {
  for (const el of root.querySelectorAll("time[data-stamp]")) {
    const date = new Date(Number(el.dataset.stamp) * 1000);
    el.dateTime = date.toISOString();
    el.textContent = date.toLocaleString([], {month: "short", day: "numeric", hour: "numeric", minute: "2-digit"});
  }
}
showTimes(document);
for (const button of document.querySelectorAll("[data-copy]")) {
  button.addEventListener("click", async () => {
    const field = document.getElementById(button.dataset.copy);
    const code = field.id === "code";
    const address = document.getElementById("address").textContent;
    const text = code ? `On your Windows PC, go to ${address} and enter ${field.value}` : field.value;
    const feedback = button.nextElementSibling;
    for (const message of document.querySelectorAll(".share-option [role=status]")) message.textContent = "";
    try {
      await navigator.clipboard.writeText(text);
      feedback.textContent = code ? "Address and code copied." : "Link copied.";
    } catch {
      field.focus();
      field.select();
      feedback.textContent = code
        ? `Copy the selected code and share it with the address ${address}.`
        : "The link is selected. Use your device’s Copy command.";
    }
  });
}
const statusLine = document.getElementById("refresh");
let busy = false;

function replaceSection(current, update) {
  for (const details of current.querySelectorAll("details[open]")) {
    const id = details.closest("[data-device]")?.dataset.device;
    const next = [...update.querySelectorAll("[data-device]")].find(item => item.dataset.device === id);
    if (next?.querySelector("details")) next.querySelector("details").open = true;
  }
  if (current.innerHTML === update.innerHTML) return;
  const focused = current.contains(document.activeElement) ? document.activeElement : null;
  const action = focused?.closest("form")?.getAttribute("action");
  const device = focused?.closest("[data-device]")?.dataset.device;
  current.replaceWith(update);
  if (focused) {
    const form = [...update.querySelectorAll("form")].find(item => item.getAttribute("action") === action);
    const panel = [...update.querySelectorAll("[data-device]")].find(item => item.dataset.device === device);
    const fallback = focused.matches("summary") ? panel?.querySelector("summary") : panel?.querySelector("h3");
    const target = form?.querySelector("button") || fallback || update.querySelector("h2");
    target?.focus({preventScroll: true});
  }
}

async function refresh() {
  if (busy || document.hidden) return;
  busy = true;
  try {
    const response = await fetch("/inbox", {cache: "no-store", signal: AbortSignal.timeout(8000)});
    if (!response.ok) throw new Error("Inbox unavailable");
    const next = new DOMParser().parseFromString(await response.text(), "text/html");
    showTimes(next);
    for (const id of ["work", "history"]) {
      const current = document.getElementById(id);
      const update = next.getElementById(id);
      if (!update) throw new Error("Inbox unavailable");
      replaceSection(current, update);
    }
    if (statusLine.textContent !== "Live updates") statusLine.textContent = "Live updates";
  } catch {
    statusLine.textContent = "Offline · Retrying…";
  } finally {
    busy = false;
  }
}
if (statusLine) {
  document.addEventListener("visibilitychange", refresh);
  setInterval(refresh, 5000);
  document.getElementById("invite")?.addEventListener("submit", event => {
    const button = event.target.querySelector("button");
    button.disabled = true;
    button.textContent = "Preparing invitation…";
  });
  addEventListener("pageshow", event => { if (event.persisted) location.reload(); });
}
