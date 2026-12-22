import { useEffect, useId, useRef, useState, type KeyboardEvent } from 'react'
import { Check, ChevronDown } from 'lucide-react'
import clsx from 'clsx'

export interface SelectOption {
  value: string
  label: string
}

interface SelectFieldProps {
  value: string
  options: SelectOption[]
  onChange: (value: string) => void
  id?: string
  className?: string
  disabled?: boolean
  placeholder?: string
  'aria-label'?: string
  'data-testid'?: string
}

/// Accessible custom select. Native GTK dropdowns paint their own selection
/// colour, which measured 3.65:1 on the target system; this listbox uses the
/// application palette and supports pointer + keyboard selection.
export default function SelectField({
  value,
  options,
  onChange,
  id,
  className,
  disabled = false,
  placeholder,
  'aria-label': ariaLabel,
  'data-testid': testId,
}: SelectFieldProps) {
  const generatedId = useId()
  const controlId = id ?? `select-${generatedId.replace(/:/g, '')}`
  const listboxId = `${controlId}-listbox`
  const rootRef = useRef<HTMLDivElement>(null)
  const buttonRef = useRef<HTMLButtonElement>(null)
  const [open, setOpen] = useState(false)
  const selectedIndex = Math.max(0, options.findIndex(option => option.value === value))
  const [activeIndex, setActiveIndex] = useState(selectedIndex)
  const selected = options.find(option => option.value === value)

  useEffect(() => {
    if (!open) return
    const closeOutside = (event: PointerEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) {
        setOpen(false)
      }
    }
    document.addEventListener('pointerdown', closeOutside)
    return () => document.removeEventListener('pointerdown', closeOutside)
  }, [open])

  useEffect(() => {
    if (!open) return
    const element = document.getElementById(`${listboxId}-option-${activeIndex}`)
    if (element && typeof element.scrollIntoView === 'function') {
      element.scrollIntoView({ block: 'nearest' })
    }
  }, [open, activeIndex, listboxId])

  const openList = () => {
    if (options.length === 0) return
    setActiveIndex(selectedIndex)
    setOpen(true)
  }

  const choose = (option: SelectOption) => {
    setOpen(false)
    if (option.value !== value) onChange(option.value)
    buttonRef.current?.focus()
  }

  const handleKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (disabled || options.length === 0) return
    const last = options.length - 1
    switch (event.key) {
      case 'ArrowDown':
        event.preventDefault()
        if (!open) openList()
        else setActiveIndex(index => Math.min(last, index + 1))
        break
      case 'ArrowUp':
        event.preventDefault()
        if (!open) openList()
        else setActiveIndex(index => Math.max(0, index - 1))
        break
      case 'Home':
        if (open) {
          event.preventDefault()
          setActiveIndex(0)
        }
        break
      case 'End':
        if (open) {
          event.preventDefault()
          setActiveIndex(last)
        }
        break
      case 'Enter':
      case ' ':
        if (open) {
          event.preventDefault()
          const option = options[activeIndex]
          if (option) choose(option)
        }
        break
      case 'Escape':
        if (open) {
          event.preventDefault()
          event.stopPropagation()
          setOpen(false)
        }
        break
      case 'Tab':
        if (open) setOpen(false)
        break
    }
  }

  return (
    <div ref={rootRef} className="relative w-full">
      <button
        ref={buttonRef}
        id={controlId}
        type="button"
        role="combobox"
        data-testid={testId}
        aria-label={ariaLabel}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={open ? listboxId : undefined}
        aria-activedescendant={open ? `${listboxId}-option-${activeIndex}` : undefined}
        disabled={disabled}
        onClick={() => {
          if (disabled) return
          if (open) setOpen(false)
          else openList()
        }}
        onKeyDown={handleKeyDown}
        className={clsx(
          'flex w-full items-center justify-between gap-2 text-left disabled:cursor-not-allowed disabled:opacity-50',
          className ?? 'input-field',
        )}
      >
        <span className="min-w-0 flex-1 truncate">{selected?.label ?? placeholder ?? ''}</span>
        <ChevronDown
          size={14}
          aria-hidden="true"
          className={clsx(
            'flex-shrink-0 text-gray-400 transition-transform duration-150',
            open && 'rotate-180',
          )}
        />
      </button>
      {open && !disabled && (
        <ul
          id={listboxId}
          role="listbox"
          aria-label={ariaLabel}
          aria-labelledby={ariaLabel ? undefined : controlId}
          className="absolute left-0 right-0 top-full z-50 mt-1 max-h-60 overflow-y-auto rounded-lg border border-vtorrent-900/60 bg-navy-900 py-1 text-sm shadow-xl"
        >
          {options.map((option, index) => (
            <li
              key={option.value}
              id={`${listboxId}-option-${index}`}
              role="option"
              aria-selected={option.value === value}
              className={clsx(
                'flex cursor-pointer items-center justify-between gap-2 px-3 py-2',
                option.value === value
                  ? index === activeIndex
                    ? 'bg-vtorrent-500/25 text-vtorrent-300'
                    : 'bg-vtorrent-500/15 text-vtorrent-300'
                  : index === activeIndex
                    ? 'bg-navy-800 text-gray-100'
                    : 'text-gray-200 hover:bg-navy-800',
              )}
              onMouseDown={event => event.preventDefault()}
              onClick={() => choose(option)}
            >
              <span className="min-w-0 flex-1 break-words">{option.label}</span>
              {option.value === value && <Check size={13} className="flex-shrink-0" />}
            </li>
          ))}
        </ul>
      )}
    </div>
  )
}
