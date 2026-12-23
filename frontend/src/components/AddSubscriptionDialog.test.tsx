import { createRef } from "react";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { FeedCandidate } from "../api";
import { createTranslator } from "../i18n";
import { AddSubscriptionDialog, type AddSubscriptionDialogProps } from "./AddSubscriptionDialog";

const t = createTranslator("en");

const MULTI_CANDIDATES: FeedCandidate[] = [
  {
    url: "https://www.caranddriver.com/es/rss/all.xml",
    title: "Car and Driver",
    mime_type: "application/rss+xml",
  },
  {
    url: "https://www.caranddriver.com/es/rss/news.xml",
    title: "Car and Driver News",
    mime_type: "application/atom+xml",
  },
];

function renderDialog(overrides: Partial<AddSubscriptionDialogProps> = {}) {
  const props: AddSubscriptionDialogProps = {
    open: true,
    dialogRef: createRef<HTMLElement>(),
    folders: ["Tech", "Inbox", "Cars", "Tech"],
    t,
    onClose: vi.fn(),
    onDiscover: vi.fn().mockResolvedValue([]),
    onSubscribe: vi.fn().mockResolvedValue(undefined),
    ...overrides,
  };
  const result = render(<AddSubscriptionDialog {...props} />);
  return { ...result, props };
}

afterEach(() => {
  cleanup();
});

describe("AddSubscriptionDialog", () => {
  it("keeps the website URL input editable on open and after discovering multiple candidates", async () => {
    const user = userEvent.setup();
    const onDiscover = vi.fn().mockResolvedValue(MULTI_CANDIDATES);
    renderDialog({ onDiscover });

    const urlInput = screen.getByLabelText(t("add.urlLabel")) as HTMLInputElement;
    expect(urlInput).not.toHaveAttribute("readonly");

    await user.type(urlInput, "https://www.caranddriver.com/es");
    expect(urlInput.value).toBe("https://www.caranddriver.com/es");

    await user.click(screen.getByRole("button", { name: t("add.searchFeeds") }));

    await screen.findByLabelText(t("add.candidatesLabel"));
    expect(urlInput).not.toHaveAttribute("readonly");

    await user.clear(urlInput);
    await user.type(urlInput, "https://example.com");
    expect(urlInput.value).toBe("https://example.com");
  });

  it("clears candidates, selected candidate, and error when editing the URL", async () => {
    const user = userEvent.setup();
    const onDiscover = vi.fn().mockResolvedValue(MULTI_CANDIDATES);
    const onSubscribe = vi.fn().mockRejectedValue(new Error("Subscribe failed"));
    renderDialog({ onDiscover, onSubscribe });

    const urlInput = screen.getByLabelText(t("add.urlLabel"));
    await user.type(urlInput, "https://www.caranddriver.com/es");
    await user.click(screen.getByRole("button", { name: t("add.searchFeeds") }));

    await screen.findByLabelText(t("add.candidatesLabel"));
    expect(screen.getByRole("button", { name: t("add.followSelected") })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: t("add.followSelected") }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Subscribe failed");

    await user.type(urlInput, "/news");

    expect(screen.queryByLabelText(t("add.candidatesLabel"))).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: t("add.searchFeeds") })).toBeInTheDocument();
  });

  it("resets URL, candidates, folder, and error when closed and reopened", async () => {
    const user = userEvent.setup();
    const onDiscover = vi.fn().mockResolvedValue(MULTI_CANDIDATES);
    const { rerender, props } = renderDialog({ onDiscover });

    const urlInput = screen.getByLabelText(t("add.urlLabel"));
    await user.type(urlInput, "https://www.caranddriver.com/es");
    await user.click(screen.getByRole("button", { name: t("add.searchFeeds") }));
    await screen.findByLabelText(t("add.candidatesLabel"));

    const folderInput = screen.getByRole("combobox", { name: t("add.folderLabel") });
    await user.clear(folderInput);
    await user.type(folderInput, "Cars");

    rerender(<AddSubscriptionDialog {...props} open={false} />);
    rerender(<AddSubscriptionDialog {...props} open={true} />);

    const reopenedUrlInput = screen.getByLabelText(t("add.urlLabel")) as HTMLInputElement;
    const reopenedFolderInput = screen.getByRole("combobox", { name: t("add.folderLabel") }) as HTMLInputElement;

    expect(reopenedUrlInput.value).toBe("");
    expect(reopenedUrlInput).not.toHaveAttribute("readonly");
    expect(reopenedFolderInput.value).toBe("Inbox");
    expect(screen.queryByLabelText(t("add.candidatesLabel"))).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: t("add.searchFeeds") })).toBeInTheDocument();
  });

  it("clears candidates and focuses the URL input when clicking Try another URL", async () => {
    const user = userEvent.setup();
    const onDiscover = vi.fn().mockResolvedValue(MULTI_CANDIDATES);
    renderDialog({ onDiscover });

    const urlInput = screen.getByLabelText(t("add.urlLabel"));
    await user.type(urlInput, "https://www.caranddriver.com/es");
    await user.click(screen.getByRole("button", { name: t("add.searchFeeds") }));

    await screen.findByLabelText(t("add.candidatesLabel"));
    await user.click(screen.getByRole("button", { name: t("add.tryAnother") }));

    expect(screen.queryByLabelText(t("add.candidatesLabel"))).not.toBeInTheDocument();
    expect(urlInput).toHaveFocus();
  });

  it("opens the folder dropdown on focus/click and toggle button with deduplicated folders", async () => {
    const user = userEvent.setup();
    renderDialog();

    const folderInput = screen.getByRole("combobox", { name: t("add.folderLabel") });
    expect(folderInput).toHaveAttribute("aria-expanded", "false");

    await user.click(folderInput);
    expect(folderInput).toHaveAttribute("aria-expanded", "true");

    const listbox = screen.getByRole("listbox", { name: t("add.folderLabel") });
    const options = Array.from(listbox.querySelectorAll('[role="option"]')).map((el) => el.textContent);
    expect(options).toEqual(["Inbox", "Tech", "Cars"]);

    const toggleButton = screen.getByRole("button", { name: t("add.folderLabel") });
    await user.click(toggleButton);
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();

    await user.click(toggleButton);
    expect(screen.getByRole("listbox", { name: t("add.folderLabel") })).toBeInTheDocument();
  });

  it("selects a folder from the dropdown and submits with that folder", async () => {
    const user = userEvent.setup();
    const onDiscover = vi.fn().mockResolvedValue([MULTI_CANDIDATES[0]]);
    const onSubscribe = vi.fn().mockResolvedValue(undefined);
    renderDialog({ onDiscover, onSubscribe });

    await user.type(screen.getByLabelText(t("add.urlLabel")), "https://www.caranddriver.com/es/rss/all.xml");

    const folderInput = screen.getByRole("combobox", { name: t("add.folderLabel") });
    await user.click(folderInput);
    await user.click(screen.getByRole("option", { name: "Cars" }));

    expect((folderInput as HTMLInputElement).value).toBe("Cars");
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: t("add.searchFeeds") }));

    await waitFor(() => {
      expect(onSubscribe).toHaveBeenCalledWith("https://www.caranddriver.com/es/rss/all.xml", "Cars");
    });
  });

  it("filters the folder list when typing and allows entering a custom folder name", async () => {
    const user = userEvent.setup();
    const onDiscover = vi.fn().mockResolvedValue([MULTI_CANDIDATES[0]]);
    const onSubscribe = vi.fn().mockResolvedValue(undefined);
    renderDialog({ onDiscover, onSubscribe });

    await user.type(screen.getByLabelText(t("add.urlLabel")), "https://example.com/feed.xml");

    const folderInput = screen.getByRole("combobox", { name: t("add.folderLabel") });
    await user.clear(folderInput);
    await user.type(folderInput, "te");

    const options = screen.getAllByRole("option");
    expect(options.map((o) => o.textContent)).toEqual(["Tech"]);

    await user.clear(folderInput);
    await user.type(folderInput, "Custom Folder");
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: t("add.searchFeeds") }));

    await waitFor(() => {
      expect(onSubscribe).toHaveBeenCalledWith("https://www.caranddriver.com/es/rss/all.xml", "Custom Folder");
    });
  });

  it("supports keyboard navigation in the folder combobox without submitting or closing the modal", async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    const onDiscover = vi.fn();
    renderDialog({ onClose, onDiscover });

    const folderInput = screen.getByRole("combobox", { name: t("add.folderLabel") }) as HTMLInputElement;
    await user.click(folderInput);

    await user.keyboard("{ArrowDown}");
    expect(screen.getByRole("option", { name: "Tech" })).toHaveClass("is-highlighted");

    await user.keyboard("{ArrowDown}");
    expect(screen.getByRole("option", { name: "Cars" })).toHaveClass("is-highlighted");

    await user.keyboard("{ArrowUp}");
    expect(screen.getByRole("option", { name: "Tech" })).toHaveClass("is-highlighted");

    await user.keyboard("{Enter}");
    expect(folderInput.value).toBe("Tech");
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
    expect(onDiscover).not.toHaveBeenCalled();

    await user.click(folderInput);
    expect(screen.getByRole("listbox")).toBeInTheDocument();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });

  it("shows an error for invalid URLs and handles single and multi-candidate submit flows", async () => {
    const user = userEvent.setup();
    const onDiscover = vi.fn().mockResolvedValue(MULTI_CANDIDATES);
    const onSubscribe = vi.fn().mockResolvedValue(undefined);
    renderDialog({ onDiscover, onSubscribe });

    const urlInput = screen.getByLabelText(t("add.urlLabel"));
    await user.type(urlInput, "ftp://invalid.example.com");
    fireEvent.submit(urlInput.closest("form")!);

    expect(await screen.findByRole("alert")).toHaveTextContent(t("add.invalidUrl"));
    expect(onDiscover).not.toHaveBeenCalled();

    await user.clear(urlInput);
    await user.type(urlInput, "https://www.caranddriver.com/es");
    await user.click(screen.getByRole("button", { name: t("add.searchFeeds") }));

    const select = await screen.findByLabelText(t("add.candidatesLabel"));
    await user.selectOptions(select, MULTI_CANDIDATES[1].url);
    await user.click(screen.getByRole("button", { name: t("add.followSelected") }));

    await waitFor(() => {
      expect(onSubscribe).toHaveBeenCalledWith(MULTI_CANDIDATES[1].url, "Inbox");
    });
  });
});
