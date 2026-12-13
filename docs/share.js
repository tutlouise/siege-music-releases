const button = document.getElementById('copy');
const text = button.querySelector('span');
const link = document.querySelector('link[rel="canonical"]').href;
let timer;
button.hidden = false;
button.addEventListener('click', async () => {
  try {
    await navigator.clipboard.writeText(link);
    text.textContent = 'Copied';
    clearTimeout(timer);
    timer = setTimeout(() => { text.textContent = 'Copy link'; }, 2200);
  } catch {
    window.prompt('Copy the Siege Music link', link);
  }
});
