// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import SelectField from './SelectField'

const options = [
  { value: 'a', label: 'Alpha' },
  { value: 'b', label: 'Beta' },
  { value: 'c', label: 'Gamma' },
]

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

function rectAt(top: number): DOMRect {
  return {
    top,
    bottom: top + 28,
    left: 10,
    right: 190,
    width: 180,
    height: 28,
    x: 10,
    y: top,
    toJSON: () => ({}),
  } as DOMRect
}

function renderChoice(onChange = vi.fn(), value = 'a', disabled = false) {
  render(
    <>
      <label htmlFor="choice">Choice</label>
      <SelectField
        id="choice"
        aria-label="Choice"
        required
        value={value}
        options={options}
        onChange={onChange}
        disabled={disabled}
      />
    </>,
  )
  return { onChange, combo: screen.getByRole('combobox', { name: 'Choice' }) }
}

describe('SelectField', () => {
  it('opens a listbox and selects with a pointer', () => {
    const { combo, onChange } = renderChoice()
    expect(combo).toHaveAttribute('aria-expanded', 'false')
    expect(combo).toHaveTextContent('Alpha')

    fireEvent.click(combo)
    expect(combo).toHaveAttribute('aria-expanded', 'true')
    expect(screen.getByRole('listbox', { name: 'Choice' })).toHaveAttribute(
      'data-placement',
      'bottom',
    )
    expect(screen.getByRole('option', { name: 'Alpha' })).toHaveAttribute('aria-selected', 'true')
    fireEvent.click(screen.getByRole('option', { name: 'Gamma' }))
    expect(onChange).toHaveBeenCalledWith('c')
    expect(combo).toHaveAttribute('aria-expanded', 'false')
  })

  it('supports arrow navigation, Enter selection and Escape dismissal', () => {
    const { combo, onChange } = renderChoice()
    combo.focus()
    fireEvent.keyDown(combo, { key: 'ArrowDown' })
    expect(combo).toHaveAttribute('aria-expanded', 'true')
    fireEvent.keyDown(combo, { key: 'ArrowDown' })
    fireEvent.keyDown(combo, { key: 'Enter' })
    expect(onChange).toHaveBeenCalledWith('b')
    expect(combo).toHaveAttribute('aria-expanded', 'false')

    fireEvent.click(combo)
    fireEvent.keyDown(combo, { key: 'Escape' })
    expect(combo).toHaveAttribute('aria-expanded', 'false')
  })

  it('supports type-ahead matching and exposes required state', () => {
    const { combo, onChange } = renderChoice()
    expect(combo).toHaveAttribute('aria-required', 'true')
    combo.focus()
    fireEvent.keyDown(combo, { key: 'g' })
    expect(combo).toHaveAttribute('aria-expanded', 'true')
    expect(combo).toHaveAttribute('aria-activedescendant', expect.stringContaining('option-2'))
    fireEvent.keyDown(combo, { key: 'Enter' })
    expect(onChange).toHaveBeenCalledWith('c')
  })

  it('closes an open listbox when disabled becomes true', () => {
    const onChange = vi.fn()
    const { rerender } = render(
      <>
        <label htmlFor="choice">Choice</label>
        <SelectField id="choice" aria-label="Choice" value="a" options={options} onChange={onChange} />
      </>,
    )
    const combo = screen.getByRole('combobox', { name: 'Choice' })
    fireEvent.click(combo)
    expect(combo).toHaveAttribute('aria-expanded', 'true')
    rerender(
      <>
        <label htmlFor="choice">Choice</label>
        <SelectField id="choice" aria-label="Choice" value="a" options={options} onChange={onChange} disabled />
      </>,
    )
    expect(combo).toHaveAttribute('aria-expanded', 'false')
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument()
  })

  it('closes when options become empty and stays closed when they repopulate', () => {
    const view = (choices: typeof options) => (
      <>
        <label htmlFor="choice">Choice</label>
        <SelectField
          id="choice"
          aria-label="Choice"
          value="a"
          options={choices}
          onChange={vi.fn()}
        />
      </>
    )
    const { rerender } = render(view(options))
    const combo = screen.getByRole('combobox', { name: 'Choice' })
    fireEvent.click(combo)
    expect(combo).toHaveAttribute('aria-expanded', 'true')

    rerender(view([]))
    expect(combo).toHaveAttribute('aria-expanded', 'false')
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument()

    rerender(view(options))
    expect(combo).toHaveAttribute('aria-expanded', 'false')
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument()
  })

  it('opens upward when there is not enough room below', () => {
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue(rectAt(700))
    const { combo } = renderChoice()
    fireEvent.click(combo)
    const listbox = screen.getByRole('listbox', { name: 'Choice' })
    expect(listbox).toHaveAttribute('data-placement', 'top')
    expect(listbox).toHaveClass('bottom-full')
    expect(listbox).not.toHaveClass('top-full')
  })

  it('repositions while open on resize and ancestor scroll', () => {
    let rect = rectAt(50)
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(() => rect)
    const { combo } = renderChoice()
    fireEvent.click(combo)
    expect(screen.getByRole('listbox', { name: 'Choice' })).toHaveAttribute(
      'data-placement',
      'bottom',
    )

    rect = rectAt(700)
    fireEvent(window, new Event('resize'))
    expect(screen.getByRole('listbox', { name: 'Choice' })).toHaveAttribute(
      'data-placement',
      'top',
    )

    rect = rectAt(50)
    fireEvent(window, new Event('scroll'))
    expect(screen.getByRole('listbox', { name: 'Choice' })).toHaveAttribute(
      'data-placement',
      'bottom',
    )
  })

  it('uses viewport placement for keyboard and type-ahead opening', () => {
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue(rectAt(700))
    const first = renderChoice()
    first.combo.focus()
    fireEvent.keyDown(first.combo, { key: 'ArrowDown' })
    expect(screen.getByRole('listbox', { name: 'Choice' })).toHaveAttribute('data-placement', 'top')

    cleanup()
    const second = renderChoice()
    second.combo.focus()
    fireEvent.keyDown(second.combo, { key: 'g' })
    expect(screen.getByRole('listbox', { name: 'Choice' })).toHaveAttribute('data-placement', 'top')
  })

  it('closes when clicking outside and stays closed while disabled', () => {
    const { combo } = renderChoice(vi.fn(), 'a')
    fireEvent.click(combo)
    fireEvent.pointerDown(document.body)
    expect(combo).toHaveAttribute('aria-expanded', 'false')

    cleanup()
    const disabled = renderChoice(vi.fn(), 'a', true)
    expect(disabled.combo).toBeDisabled()
    fireEvent.click(disabled.combo)
    expect(disabled.combo).toHaveAttribute('aria-expanded', 'false')
  })
})
