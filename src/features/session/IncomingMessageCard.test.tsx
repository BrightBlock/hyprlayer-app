// @vitest-environment jsdom
import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { IncomingMessageCard } from "./IncomingMessageCard";
import { keepBreaks, parseIncomingMessage } from "./incomingMessage";

afterEach(cleanup);

describe("keepBreaks", () => {
  it("holds a fence open past shorter ones inside it", () => {
    expect(keepBreaks("````bash\n```\n~~~~\n````sh\nls\n````\ndone")).toBe(
      "````bash\n```\n~~~~\n````sh\nls\n````\ndone  ",
    );
  });

  it("ends prose lines in a hard break and leaves blank lines and fences", () => {
    expect(keepBreaks("## Title\nBash command\n\n```sh\nls  -a\n```\ndone")).toBe(
      "## Title  \nBash command  \n\n```sh\nls  -a\n```\ndone  ",
    );
  });
});

describe("IncomingMessageCard", () => {
  it("renders the body under the header as Markdown, keeping single line breaks", () => {
    const body = "## Result\n\n**Verdict:** pass\nsecond line\n\n| check | result |\n|---|---|\n| fmt | pass |";
    const message = parseIncomingMessage(`[from agent "Scout" · abc12345]\n${body}`)!;
    const { container } = render(<IncomingMessageCard message={message} />);
    expect(container.querySelector(".md h2")?.textContent).toBe("Result");
    expect(container.querySelector(".md strong")?.textContent).toBe("Verdict:");
    expect(container.querySelectorAll(".md td")).toHaveLength(2);
    expect(container.querySelector(".md p br")).toBeTruthy();
    expect(container.textContent).not.toMatch(/\*\*|##|\|/);
  });
});
