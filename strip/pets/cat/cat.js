// The pet in the strip above the touch panel. Another file like this one can replace it, see
// "Change the pet" in the README.
//
// All drawings are in SVG, 420 x 100 pixels, with the floor at the bottom. The room is always
// there, and the pet does something else in it every hour. For each activity:
//   hours   optional, from this to that hour of the day. At any time if left out.
//   places  optional, how many pixels to move the drawing to the right. One of them each time.
//
// Drawings are black. These classes, from index.html, change that:
//   w         white
//   line      a thin line, "line thick" a thicker one, "line w" a white one
//   limb      a thick line, for legs and tails
//   outlined  a white border, to stand out from what is behind it
//   halo      everything inside is white and a bit larger, to put behind the same drawing
{
  const face = (x, y) => `
    <path d="M${x - 19} ${y} l1 -25 l14 11 h8 l14 -11 l1 25z"/>
    <ellipse cx="${x}" cy="${y}" rx="21" ry="17"/>`;
  const openEyes = (x, y) => `
    <ellipse class="w" cx="${x - 9}" cy="${y - 1}" rx="5" ry="5.5"/><ellipse cx="${x - 9}" cy="${y - 1}" rx="2" ry="4.5"/>
    <ellipse class="w" cx="${x + 9}" cy="${y - 1}" rx="5" ry="5.5"/><ellipse cx="${x + 9}" cy="${y - 1}" rx="2" ry="4.5"/>
    <path class="w" d="M${x - 3} ${y + 6}h6l-3 4z"/>`;
  const closedEyes = (x, y) => `
    <path class="line w" d="M${x - 13} ${y}q4 5 8 0M${x + 5} ${y}q4 5 8 0"/>
    <path class="w" d="M${x - 2.5} ${y + 6}h5l-2.5 3.5z"/>`;
  const whiskers = (x, y) => `
    <path class="line" d="M${x - 19} ${y + 5}l-12 -3M${x - 19} ${y + 9}l-12 2M${x + 19} ${y + 5}l12 -3M${x + 19} ${y + 9}l12 2"/>`;

  // Smaller than drawn below, to fit into the room, and in front of the furniture
  const cat = (x, y, drawing, scale = "0.8") => `
    <g transform="translate(${x} ${y}) scale(${scale})"><g class="halo">${drawing}</g>${drawing}</g>`;

  const pillow = `
    <path class="line thick" d="M7 80Q17 84 28 82Q58 77 88 82Q99 84 109 80Q104 89 109 98Q99 95 88 97Q58 99 28 97Q17 95 7 98Q12 89 7 80z"/>
    <path class="line" d="M16 89h8M92 89h8"/>`;
  const windowFrame = `
    <path class="line thick" d="M150 3H250V62H150zM200 3V62M150 31H250"/>
    <path d="M142 62H258V68H142z"/>`;
  const bowl = `
    <path class="outlined" d="M364 98L359 84H413L408 98z"/>
    <path class="w" d="M379 91a6 3.5 0 0 1 9 -1l5 -2.5v7l-5 -2.5a6 3.5 0 0 1 -9 -1z"/>`;

  const day = [8, 21];
  const night = [22, 7];

  window.pet = {
    name: "Cat",
    room: pillow + windowFrame + bowl,
    activities: [
      {
        name: "sleeping",
        hours: night,
        drawing: `
          <path d="M172 9a8 8 0 1 0 9 11a9 9 0 0 1 -9 -11z"/>
          <circle cx="216" cy="14" r="1.5"/><circle cx="234" cy="22" r="1.5"/><circle cx="222" cy="46" r="1.5"/><circle cx="164" cy="46" r="1.5"/>` + cat(-10, 15, `
          <path d="M46 88C40 56 70 46 94 48C124 50 138 70 130 88z"/>
          <g class="outlined">${face(52, 72)}</g>${closedEyes(52, 72)}
          <path class="limb outlined" d="M124 78C122 92 100 86 82 84"/><path class="limb" d="M124 78C122 92 100 86 82 84"/>
          <path class="line" d="M84 34h9l-9 10h9M102 16h12l-12 13h12"/>`),
      },
      {
        name: "sitting",
        hours: day,
        places: [95, 240],
        drawing: cat(0, 20, `
          <path class="limb" d="M100 94C130 98 138 78 126 64"/>
          <path d="M54 100C46 72 60 48 80 48C100 48 114 72 106 100z"/>
          ${face(80, 36)}${openEyes(80, 36)}${whiskers(80, 36)}
          <path class="line w" d="M80 100V82"/>`),
      },
      {
        name: "walking",
        hours: day,
        places: [110, 235],
        drawing: cat(0, 20, `
          <path class="limb" d="M124 56C146 52 128 26 146 16"/>
          <path class="limb" d="M56 66L46 96M66 68L72 96M108 66L100 96M118 64L128 96"/>
          <path d="M44 46C60 40 104 40 118 44C132 48 130 72 116 74C96 78 72 78 56 74C44 70 38 56 44 46z"/>
          <g class="outlined">${face(38, 40)}</g>${openEyes(38, 40)}${whiskers(38, 40)}`),
      },
      {
        name: "stretching",
        hours: day,
        places: [105, 230],
        drawing: cat(0, 20, `
          <path class="limb" d="M120 46C140 44 134 20 150 14"/>
          <path class="limb" d="M118 56L114 96M126 56L128 96M62 86L18 95M66 90L28 96"/>
          <path d="M44 84C66 76 80 40 112 38C134 38 138 60 126 68C108 76 86 96 58 97C46 98 38 90 44 84z"/>
          <g class="outlined">${face(48, 72)}</g>${closedEyes(48, 72)}`),
      },
      {
        name: "playing",
        hours: day,
        places: [110, 230],
        drawing: cat(0, 20, `
          <path class="limb" d="M132 90C156 92 154 68 144 60"/>
          <path d="M70 100C70 66 92 50 112 54C138 58 146 84 138 100z"/>
          <path class="limb" d="M84 74L50 66"/>
          <g class="outlined">${face(88, 46)}</g>${openEyes(88, 46)}${whiskers(88, 46)}
          <circle cx="30" cy="84" r="16"/>
          <path class="line w" d="M18 78Q32 74 42 90M16 86Q30 82 36 96M26 70Q42 74 44 82"/>
          <path class="line" d="M34 99Q48 92 54 98T72 98"/>`),
      },
      {
        name: "eating",
        hours: day,
        drawing: cat(420, 20, `
          <path class="limb" d="M134 88C158 90 150 66 158 56"/>
          <path d="M56 100C52 74 78 54 106 56C136 58 146 82 138 100z"/>
          <g class="outlined">${face(50, 68)}</g>${closedEyes(50, 68)}`, "-0.8 0.8") + bowl,
      },
      {
        name: "at the window",
        hours: day,
        drawing: `
          <path class="line" d="M162 16q5 -6 9 0q5 -6 9 0M174 25q4 -5 7 0q4 -5 7 0"/>` + cat(152, 3, `
          <g class="outlined"><path d="M82 86C76 62 88 46 104 46C120 46 132 62 126 86z"/>${face(104, 38)}</g>
          <path class="limb" d="M118 82C132 84 128 96 138 98"/>`, "0.7"),
      },
      {
        name: "resting",
        hours: day,
        places: [100, 240],
        drawing: cat(0, 20, `
          <path d="M34 100C26 70 56 54 90 56C130 58 142 82 134 100z"/>
          <g class="outlined">${face(56, 56)}</g>${closedEyes(56, 56)}${whiskers(56, 56)}
          <path class="limb outlined" d="M130 92C112 98 96 94 84 95"/><path class="limb" d="M130 92C112 98 96 94 84 95"/>`),
      },
    ],
  };
}
