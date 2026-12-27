/**
 * Installs stand-ins for HTMLDialogElement.prototype.showModal/close in jsdom
 * tests and returns a restore function that puts the original descriptors back.
 */
export function stubDialog(): () => void {
  const showModalDesc = Object.getOwnPropertyDescriptor(
    HTMLDialogElement.prototype,
    "showModal",
  );
  const closeDesc = Object.getOwnPropertyDescriptor(
    HTMLDialogElement.prototype,
    "close",
  );

  Object.defineProperty(HTMLDialogElement.prototype, "showModal", {
    configurable: true,
    writable: true,
    value(this: HTMLDialogElement) {
      this.setAttribute("open", "");
    },
  });
  Object.defineProperty(HTMLDialogElement.prototype, "close", {
    configurable: true,
    writable: true,
    value(this: HTMLDialogElement) {
      this.removeAttribute("open");
    },
  });

  return () => {
    if (closeDesc !== undefined) {
      Object.defineProperty(HTMLDialogElement.prototype, "close", closeDesc);
    } else {
      Reflect.deleteProperty(HTMLDialogElement.prototype, "close");
    }
    if (showModalDesc !== undefined) {
      Object.defineProperty(
        HTMLDialogElement.prototype,
        "showModal",
        showModalDesc,
      );
    } else {
      Reflect.deleteProperty(HTMLDialogElement.prototype, "showModal");
    }
  };
}
