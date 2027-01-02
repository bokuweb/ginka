// Optional DOM integration test. Run with Node and Playwright's Chromium.
// CHROMIUM_EXECUTABLE selects a local browser for an offline run.
const { chromium } = require("playwright");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const template = fs.readFileSync(
  path.join(__dirname, "../crates/ginka-ui/src/browser_agent.js"), "utf8",
);

async function test() {
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_EXECUTABLE });
  try {
    const page = await browser.newPage();
    await page.setContent(`
      <button>Root</button>
      <div id="host"></div>
      <iframe srcdoc="<input placeholder='Name'><button onclick='this.textContent=123'>save</button>"></iframe>
      <iframe sandbox srcdoc="<button>private</button>"></iframe>
    `);
    await page.evaluate(() => {
      const host = document.querySelector("#host");
      host.attachShadow({ mode: "open" }).innerHTML =
        '<button id="inner" onclick="this.textContent=456">shadow</button>';
    });
    const run = async (action) => {
      const result = JSON.parse(await page.evaluate(template
        .replace("__ACTION__", JSON.stringify(action))
        .replace("__SCRIPT__", "null")
        .replace("__CALL__", '"1"')
        .replace("__READS__", "true")
        .replace("__POST__", "return reply;")));
      assert(!result.error, result.error);
      return result.page.text;
    };
    const outline = await run({ action: "read" });
    assert.match(outline, /Name/);
    assert.doesNotMatch(outline, /private/);
    assert.match(await run({ action: "type", target: "3", text: "Ada" }), /Ada/);
    assert.match(await run({ action: "click", target: "4" }), /123/);
    assert.match(await run({ action: "click", target: "#host >>> #inner" }), /456/);
    await run({ action: "wait", text: "123" });
    await assert.rejects(run({ action: "click", target: "iframe[sandbox] >>> button" }),
      /nothing on the page matches/);
    console.log("Browser DOM checks passed");
  } finally {
    await browser.close();
  }
}

test().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
