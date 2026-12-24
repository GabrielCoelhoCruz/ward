// ward's example plugin: how long the queue has waited, and which tools fill it.
//
// ward calls `render(board)` when the panel opens or the board changes, and `run(id, board)` when the
// user runs one of the commands. `board` holds only what the user granted:
//   board.counts  { waiting, destructive, longestMs }
//   asks.read     { asks: [{ tool, title, place, command, destructive, waitedMs }] }
// A plugin reads and shows. It can't answer an ask.

function age(ms) {
  const s = Math.floor(ms / 1000);
  return s < 60 ? s + "s" : s < 3600 ? Math.floor(s / 60) + "m" : Math.floor(s / 3600) + "h";
}

module.exports = {
  render(board) {
    const rows = [];
    if (board.waiting !== undefined) {
      rows.push({ title: "Longest wait", detail: board.waiting === 0 ? "none" : age(board.longestMs) });
      rows.push({ title: "Destructive", detail: board.destructive + " of " + board.waiting });
    }
    return { rows, commands: board.asks ? [{ id: "tools", title: "Count by tool" }] : [] };
  },

  run(id, board) {
    const count = {};
    for (const ask of board.asks || []) count[ask.tool] = (count[ask.tool] || 0) + 1;
    const parts = Object.keys(count).sort().map((tool) => tool + " " + count[tool]);
    return { say: parts.length ? parts.join(", ") : "Nothing waits" };
  },
};
