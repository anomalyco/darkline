const mode = event.action === "daltonize" ? "1"
  : event.action === "focus-band" ? "2"
  : event.action === "coverage" ? "3"
  : event.action === "blueprint" ? "4"
  : event.action === "reset-lens" ? "0"
  : event.storage.mode ? event.storage.mode : "2";
return {
  controls: [
    {kind:"label",text:mode === "1" ? "Daltonization" : mode === "2" ? "Focus band" : mode === "3" ? "Ink coverage" : mode === "4" ? "Blueprint loupe" : "Original page"},
    {kind:"button",id:"daltonize",label:"Distinguish reds and greens"},
    {kind:"button",id:"focus-band",label:"Follow a line"},
    {kind:"button",id:"coverage",label:"Show ink coverage"},
    {kind:"button",id:"blueprint",label:"Inspect with blueprint loupe"},
    {kind:"button",id:"reset-lens",label:"Show original page"}
  ],
  effects:{lens:mode === "1" ? 1 : mode === "2" ? 2 : mode === "3" ? 3 : mode === "4" ? 4 : 0},
  storage:{mode:mode}
};
