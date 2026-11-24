#![cfg(feature = "script")]
//! Kept layout results, kept styles and kept inline SVGs match a fresh
//! computation (`AERO_VERIFY_MEMO`) across a run of mutations with forced
//! layouts in between.
use aero::script::{ScriptEngine, ScriptView};
use std::time::Duration;

const PAGE: &str = r#"<!doctype html>
<style>
  .card { display: flex; gap: 4px; padding: 6px; border: 1px solid #ccc }
  .card.wide { width: 300px }
  li:nth-child(odd) { color: rgb(200, 0, 0) }
  .hidden { display: none }
  .grid { display: grid; grid-template-columns: repeat(3, 1fr) }
  p ~ .after { margin-left: 10px }
</style>
<body>
<ul id=list></ul>
<div class=grid id=grid></div>
<section id=cards></section>
<svg width=20 height=20 id=icon><circle cx=10 cy=10 r=8 fill=green /></svg>
<script>
  const list = document.getElementById('list'), grid = document.getElementById('grid');
  const cards = document.getElementById('cards'), icon = document.getElementById('icon');
  const measure = () => { for (const e of document.querySelectorAll('li, .card, .grid > *')) e.getBoundingClientRect(); };
  for (let round = 0; round < 40; round++) {
    const li = document.createElement('li');
    li.textContent = 'item ' + round;
    list.insertBefore(li, round % 3 ? list.firstChild : null);
    if (round % 4 === 0 && list.children.length > 2) list.children[1].remove();
    const cell = document.createElement('span');
    cell.textContent = 'cell ' + round;
    grid.appendChild(cell);
    const card = document.createElement('div');
    card.className = 'card' + (round % 2 ? ' wide' : '');
    card.innerHTML = '<b>title ' + round + '</b><i>text</i>';
    cards.appendChild(card);
    if (round % 5 === 0) cards.firstElementChild.classList.toggle('hidden');
    if (round % 7 === 0) cards.insertAdjacentHTML('afterbegin', '<p>lead</p><div class=after>x</div>');
    document.body.style.fontSize = (14 + round % 4) + 'px';
    icon.firstElementChild.setAttribute('r', String(4 + round % 6));
    measure();
  }
  document.body.dataset.done = 'yes';
</script>"#;

#[test]
fn kept_layout_styles_and_svgs_match_fresh_results() {
    // SAFETY: the only test of this binary; set before any engine thread runs.
    unsafe { std::env::set_var("AERO_VERIFY_MEMO", "1") };
    let engine = ScriptEngine::new().unwrap();
    let result = engine
        .execute_html_in_view(
            PAGE.as_bytes(),
            Duration::from_secs(20),
            ScriptView::default(),
            None,
        )
        .unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("data-done=\"yes\""));
    let (checks, mismatches) = aero::render::memo_check::counts();
    assert!(checks >= 30, "verification ran only {checks} times");
    assert_eq!(
        mismatches, 0,
        "{mismatches} of {checks} kept results differed"
    );
}
