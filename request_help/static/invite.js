"use strict";
const button = document.getElementById("download");
const form = document.getElementById("download-form");
const code = document.getElementById("code");
const result = document.getElementById("result");
const ticket = location.hash.slice(1);
const direct = /^[A-Za-z0-9_-]{43}$/.test(ticket);
if (!direct) {
  document.getElementById("code-field").hidden = false;
  code.disabled = false;
  if (ticket) result.textContent = "This link is incomplete. Enter your code or ask Dovie for the full link.";
}
// Opening another invitation in the same tab may only change the fragment.
addEventListener("hashchange", () => location.reload());
function codeError(message) {
  result.textContent = message;
  code.setAttribute("aria-invalid", "true");
  code.setAttribute("aria-describedby", "code-hint result");
  code.focus();
}
code.addEventListener("input", () => {
  code.setAttribute("aria-invalid", "false");
  code.setAttribute("aria-describedby", "code-hint");
  result.textContent = "";
});
form.addEventListener("submit", async event => {
  event.preventDefault();
  if (button.disabled) return;
  const value = code.value.replace(/[ -]/g, "");
  if (!direct && !/^[A-HJ-KM-NP-Z2-9]{8}$/i.test(value)) {
    codeError("Check all 8 characters. Codes never use 0, 1, I, L or O.");
    return;
  }
  button.disabled = true;
  code.readOnly = true;
  result.textContent = "Preparing your download…";
  try {
    const response = await fetch(form.action, {
      method: "POST", cache: "no-store", credentials: "omit", redirect: "error",
      headers: {"Content-Type": "application/json"}, body: JSON.stringify(direct ? {ticket} : {code: value})
    });
    if (!response.ok) {
      const problem = await response.json();
      if (!direct && response.status === 410) codeError(problem.error);
      else result.textContent = problem.error || "Download unavailable. Contact Dovie.";
      return;
    }
    const file = await response.blob();
    const expected = response.headers.get("X-Content-SHA256");
    const digest = await crypto.subtle.digest("SHA-256", await file.arrayBuffer());
    const hex = Array.from(new Uint8Array(digest), n => n.toString(16).padStart(2, "0")).join("");
    if (!expected || expected !== hex) throw new Error("Invalid download");
    const link = document.createElement("a");
    link.href = URL.createObjectURL(file);
    link.download = "Request-Help.exe";
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 60000);
    document.getElementById("digest").textContent = expected;
    document.getElementById("integrity").hidden = false;
    result.textContent = "Open Request-Help.exe in your downloads to continue.";
    if (!direct) {
      code.value = "";
      form.hidden = true;
    }
  } catch {
    result.textContent = direct
      ? "We couldn’t verify the download. Try again or contact Dovie."
      : "We couldn’t verify the download. If your code no longer works, ask Dovie for a new invitation.";
  } finally {
    button.disabled = false;
    code.readOnly = false;
  }
});
button.disabled = false;
