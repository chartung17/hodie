// Small dialogs used by the main window.

import { byId, el } from "./shared";

const askDialog = byId<HTMLDialogElement>("ask");
const askTitle = byId<HTMLHeadingElement>("ask-title");
const askMessage = byId<HTMLParagraphElement>("ask-message");
const askButtons = byId<HTMLDivElement>("ask-buttons");

/**
 * Ask a question with a few answers. Resolves to the chosen answer's key, or
 * null if the user cancels (Cancel button or Escape).
 */
export function ask(title: string, message: string, answers: [key: string, label: string][]): Promise<string | null> {
  askTitle.textContent = title;
  askMessage.textContent = message;
  return new Promise((resolve) => {
    const finish = (answer: string | null) => {
      askDialog.removeEventListener("cancel", onCancel);
      askDialog.close();
      resolve(answer);
    };
    const onCancel = (event: Event) => {
      event.preventDefault();
      finish(null);
    };
    askDialog.addEventListener("cancel", onCancel);

    const cancel = el("button", undefined, "Cancel");
    cancel.type = "button";
    cancel.addEventListener("click", () => finish(null));
    const stacked = answers.length > 2;
    const buttons = answers.map(([key, label], i) => {
      const primary = !stacked && i === answers.length - 1;
      const button = el("button", primary ? "primary" : undefined, label);
      button.type = "button";
      button.addEventListener("click", () => finish(key));
      return button;
    });
    askButtons.classList.toggle("stacked", stacked);
    if (stacked) {
      askButtons.replaceChildren(...buttons, cancel);
    } else {
      askButtons.replaceChildren(el("span", "spacer"), cancel, ...buttons);
    }
    askDialog.showModal();
    (stacked ? buttons[0] : buttons[buttons.length - 1])?.focus();
  });
}
