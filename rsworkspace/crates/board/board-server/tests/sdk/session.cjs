const {createHash} = require("node:crypto");

// The test authority resolves a session whose id is the SHA-256 of a test token to that token's caller.
module.exports.signIn = async (page, token) => {
  await page.context().addCookies([{
    name: "__Host-board_session",
    value: createHash("sha256").update(token).digest("base64url"),
    url: process.env.BOARD_ENDPOINT + "/",
    secure: true,
    httpOnly: true,
    sameSite: "Lax",
  }]);
};
