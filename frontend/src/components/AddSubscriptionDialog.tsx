import { useEffect, useMemo, useRef, useState, type FormEvent, type KeyboardEvent, type RefObject } from "react";
import { ChevronDown, LoaderCircle, Plus, Rss, X } from "lucide-react";
import { safeHttpUrl, type FeedCandidate } from "../api";
import type { Translator } from "../i18n";

export type AddSubscriptionDialogProps = {
  open: boolean;
  dialogRef: RefObject<HTMLElement | null>;
  folders: string[];
  t: Translator;
  onClose: () => void;
  onDiscover: (url: string) => Promise<FeedCandidate[]>;
  onSubscribe: (url: string, folder: string) => Promise<void>;
};

const DEFAULT_FOLDER = "Inbox";

export function AddSubscriptionDialog({
  open,
  dialogRef,
  folders,
  t,
  onClose,
  onDiscover,
  onSubscribe,
}: AddSubscriptionDialogProps) {
  const [url, setUrl] = useState("");
  const [folder, setFolder] = useState(DEFAULT_FOLDER);
  const [feedCandidates, setFeedCandidates] = useState<FeedCandidate[]>([]);
  const [selectedCandidateUrl, setSelectedCandidateUrl] = useState("");
  const [addError, setAddError] = useState("");
  const [addBusy, setAddBusy] = useState(false);
  const [folderDropdownOpen, setFolderDropdownOpen] = useState(false);
  const [folderFilterActive, setFolderFilterActive] = useState(false);
  const [highlightedFolderIndex, setHighlightedFolderIndex] = useState(-1);

  const urlInputRef = useRef<HTMLInputElement>(null);
  const folderComboboxRef = useRef<HTMLDivElement>(null);
  const folderInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!open) {
      setUrl("");
      setFolder(DEFAULT_FOLDER);
      setFeedCandidates([]);
      setSelectedCandidateUrl("");
      setAddError("");
      setAddBusy(false);
      setFolderDropdownOpen(false);
      setFolderFilterActive(false);
      setHighlightedFolderIndex(-1);
    }
  }, [open]);

  useEffect(() => {
    if (!folderDropdownOpen) return;
    const handleOutsideMouseDown = (event: MouseEvent) => {
      if (folderComboboxRef.current && !folderComboboxRef.current.contains(event.target as Node)) {
        setFolderDropdownOpen(false);
        setHighlightedFolderIndex(-1);
      }
    };
    document.addEventListener("mousedown", handleOutsideMouseDown);
    return () => document.removeEventListener("mousedown", handleOutsideMouseDown);
  }, [folderDropdownOpen]);

  const folderOptions = useMemo(() => {
    const seen = new Set<string>([DEFAULT_FOLDER]);
    const unique = [DEFAULT_FOLDER];
    for (const item of folders) {
      const trimmed = item.trim();
      if (trimmed && !seen.has(trimmed)) {
        seen.add(trimmed);
        unique.push(trimmed);
      }
    }
    return unique;
  }, [folders]);

  const filteredFolderOptions = useMemo(() => {
    if (!folderFilterActive) return folderOptions;
    const query = folder.trim().toLowerCase();
    if (!query) return folderOptions;
    return folderOptions.filter((option) => option.toLowerCase().includes(query));
  }, [folder, folderFilterActive, folderOptions]);

  useEffect(() => {
    if (!folderDropdownOpen) return;
    if (filteredFolderOptions.length === 0) {
      setHighlightedFolderIndex(-1);
    } else if (highlightedFolderIndex >= filteredFolderOptions.length) {
      setHighlightedFolderIndex(0);
    }
  }, [filteredFolderOptions.length, folderDropdownOpen, highlightedFolderIndex]);

  if (!open) return null;

  const openFolderDropdown = (resetFilter: boolean) => {
    if (resetFilter) {
      setFolderFilterActive(false);
    }
    setFolderDropdownOpen(true);
    const currentIndex = folderOptions.indexOf(folder.trim() || DEFAULT_FOLDER);
    setHighlightedFolderIndex(currentIndex >= 0 ? currentIndex : 0);
  };

  const selectFolderOption = (option: string) => {
    setFolder(option);
    setFolderDropdownOpen(false);
    setFolderFilterActive(false);
    setHighlightedFolderIndex(-1);
  };

  const handleFolderKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "ArrowDown") {
      event.preventDefault();
      if (!folderDropdownOpen) {
        openFolderDropdown(true);
        return;
      }
      if (filteredFolderOptions.length > 0) {
        setHighlightedFolderIndex((prev) => (prev + 1) % filteredFolderOptions.length);
      }
      return;
    }

    if (event.key === "ArrowUp") {
      event.preventDefault();
      if (!folderDropdownOpen) {
        openFolderDropdown(true);
        return;
      }
      if (filteredFolderOptions.length > 0) {
        setHighlightedFolderIndex((prev) =>
          prev <= 0 ? filteredFolderOptions.length - 1 : prev - 1,
        );
      }
      return;
    }

    if (event.key === "Enter" && folderDropdownOpen) {
      if (highlightedFolderIndex >= 0 && highlightedFolderIndex < filteredFolderOptions.length) {
        event.preventDefault();
        selectFolderOption(filteredFolderOptions[highlightedFolderIndex]);
      }
      return;
    }

    if (event.key === "Escape" && folderDropdownOpen) {
      event.preventDefault();
      event.stopPropagation();
      setFolderDropdownOpen(false);
      setHighlightedFolderIndex(-1);
    }
  };

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    setAddError("");
    const trimmedUrl = url.trim();
    const targetFolder = folder.trim() || DEFAULT_FOLDER;
    if (!safeHttpUrl(trimmedUrl)) {
      setAddError(t("add.invalidUrl"));
      return;
    }
    setAddBusy(true);
    try {
      let candidateUrl = selectedCandidateUrl;
      if (!feedCandidates.length) {
        const discovered = await onDiscover(trimmedUrl);
        if (discovered.length > 1) {
          setFeedCandidates(discovered);
          setSelectedCandidateUrl(discovered[0].url);
          return;
        }
        candidateUrl = discovered[0]?.url || "";
      }
      if (!candidateUrl) {
        setAddError(t("add.selectCandidate"));
        return;
      }
      await onSubscribe(candidateUrl, targetFolder);
    } catch (error) {
      setAddError(error instanceof Error ? error.message : t("add.error"));
    } finally {
      setAddBusy(false);
    }
  };

  return (
    <div
      className="modal-backdrop"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <section
        ref={dialogRef}
        tabIndex={-1}
        className="add-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="add-title"
      >
        <div className="dialog-heading">
          <div className="dialog-icon"><Rss size={18} /></div>
          <button
            type="button"
            className="icon-button"
            aria-label={t("help.close")}
            onClick={onClose}
          >
            <X size={18} />
          </button>
        </div>
        <p className="eyebrow">{t("add.eyebrow")}</p>
        <h2 id="add-title">{t("add.title")}</h2>
        <p className="dialog-copy">{t("add.copy")}</p>
        <form onSubmit={handleSubmit}>
          <label className="field-label" htmlFor="feed-url">{t("add.urlLabel")}</label>
          <input
            ref={urlInputRef}
            className="text-input"
            id="feed-url"
            name="url"
            type="url"
            data-dialog-initial
            value={url}
            onChange={(event) => {
              setUrl(event.target.value);
              if (feedCandidates.length > 0) {
                setFeedCandidates([]);
                setSelectedCandidateUrl("");
              }
              if (addError) {
                setAddError("");
              }
            }}
            required
          />
          {feedCandidates.length > 0 && (
            <div className="feed-candidate-picker">
              <label className="field-label" htmlFor="feed-candidate">{t("add.candidatesLabel")}</label>
              <select
                className="text-input"
                id="feed-candidate"
                value={selectedCandidateUrl}
                onChange={(event) => setSelectedCandidateUrl(event.target.value)}
              >
                {feedCandidates.map((candidate) => (
                  <option value={candidate.url} key={candidate.url}>
                    {candidate.title} · {candidate.mime_type}
                  </option>
                ))}
              </select>
              <span className="candidate-url">{selectedCandidateUrl}</span>
              <button
                type="button"
                className="text-button"
                onClick={() => {
                  setFeedCandidates([]);
                  setSelectedCandidateUrl("");
                  setAddError("");
                  urlInputRef.current?.focus();
                }}
              >
                {t("add.tryAnother")}
              </button>
            </div>
          )}
          <label className="field-label" htmlFor="feed-folder">{t("add.folderLabel")}</label>
          <div className="folder-combobox" ref={folderComboboxRef}>
            <div className="folder-combobox-input-wrap">
              <input
                ref={folderInputRef}
                className="text-input folder-combobox-input"
                id="feed-folder"
                name="folder"
                type="text"
                role="combobox"
                aria-expanded={folderDropdownOpen}
                aria-controls="feed-folder-listbox"
                aria-autocomplete="list"
                aria-activedescendant={
                  folderDropdownOpen && highlightedFolderIndex >= 0
                    ? `feed-folder-option-${highlightedFolderIndex}`
                    : undefined
                }
                value={folder}
                maxLength={80}
                onFocus={() => openFolderDropdown(true)}
                onClick={() => {
                  if (!folderDropdownOpen) openFolderDropdown(true);
                }}
                onChange={(event) => {
                  setFolder(event.target.value);
                  setFolderFilterActive(true);
                  setFolderDropdownOpen(true);
                  setHighlightedFolderIndex(0);
                }}
                onKeyDown={handleFolderKeyDown}
              />
              <button
                type="button"
                className="folder-combobox-toggle"
                aria-label={t("add.folderLabel")}
                aria-expanded={folderDropdownOpen}
                tabIndex={-1}
                onMouseDown={(event) => {
                  event.preventDefault();
                }}
                onClick={() => {
                  if (folderDropdownOpen) {
                    setFolderDropdownOpen(false);
                    setHighlightedFolderIndex(-1);
                  } else {
                    openFolderDropdown(true);
                    folderInputRef.current?.focus();
                  }
                }}
              >
                <ChevronDown size={16} />
              </button>
            </div>
            {folderDropdownOpen && filteredFolderOptions.length > 0 && (
              <ul
                id="feed-folder-listbox"
                className="folder-combobox-list"
                role="listbox"
                aria-label={t("add.folderLabel")}
              >
                {filteredFolderOptions.map((option, index) => {
                  const isHighlighted = index === highlightedFolderIndex;
                  const isSelected = option === folder;
                  return (
                    <li
                      key={option}
                      id={`feed-folder-option-${index}`}
                      role="option"
                      aria-selected={isSelected}
                      className={
                        "folder-combobox-option" +
                        (isHighlighted ? " is-highlighted" : "") +
                        (isSelected ? " is-selected" : "")
                      }
                      onMouseEnter={() => setHighlightedFolderIndex(index)}
                      onMouseDown={(event) => {
                        event.preventDefault();
                        selectFolderOption(option);
                      }}
                    >
                      {option}
                    </li>
                  );
                })}
              </ul>
            )}
          </div>
          {addError && <p className="field-error" role="alert">{addError}</p>}
          <div className="dialog-actions">
            <button type="button" className="button button-quiet" onClick={onClose}>{t("add.cancel")}</button>
            <button type="submit" className="button button-primary" disabled={addBusy}>
              {addBusy ? <LoaderCircle className="spin" size={16} /> : <Plus size={16} />}
              {addBusy ? t("add.searching") : feedCandidates.length ? t("add.followSelected") : t("add.searchFeeds")}
            </button>
          </div>
        </form>
      </section>
    </div>
  );
}
