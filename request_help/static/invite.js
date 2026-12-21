"use strict";
const button = document.getElementById("download");
const result = document.getElementById("result");
const ticket = location.hash.slice(1);
if (/^[A-Za-z0-9_-]{43}$/.test(ticket)) {
  button.disabled = false;
} else {
  result.textContent = "This link is incomplete. Ask Dovie to send the full invitation.";
}
button.addEventListener("click", async () => {
  button.disabled = true;
  result.textContent = "Preparing your download…";
  try {
    const response = await fetch("/api/invite/download", {
      method: "POST", cache: "no-store", credentials: "omit",
      headers: {"Content-Type": "application/json"}, body: JSON.stringify({ticket})
    });
    if (!response.ok) {
      const problem = await response.json();
      result.textContent = problem.error || "Download unavailable. Contact Dovie.";
      button.disabled = response.status === 410;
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
    button.disabled = false;
  } catch {
    result.textContent = "We couldn’t verify the download. Try again or contact Dovie.";
    button.disabled = false;
  }
});
