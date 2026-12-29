"use strict";

const status = document.getElementById("status");
const send = document.getElementById("send");
const explain = document.getElementById("explain");

chrome.runtime.sendMessage({ type: "status" }, (answer) => {
  if (chrome.runtime.lastError || !answer) {
    status.textContent = "Can't tell if the app is running";
    return;
  }
  status.textContent = answer.connected
    ? `Connected on port ${answer.port}`
    : "The app isn't running";
  status.classList.toggle("ok", answer.connected);
});

function describe() {
  explain.textContent = send.checked
    ? "Downloads go to the app while it runs. To send a single link, right-click it"
    : "The browser keeps its downloads. To send a single link, right-click it";
}

chrome.storage.local.get({ sendDownloads: true }, (saved) => {
  send.checked = saved?.sendDownloads !== false;
  describe();
});

send.addEventListener("change", () => {
  chrome.storage.local.set({ sendDownloads: send.checked });
  describe();
});
