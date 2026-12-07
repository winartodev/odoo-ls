from odoo import fields, models


class XcItem(models.Model):
    _name = 'xc.item'
    _description = 'XML completion item'

    name = fields.Char()
    state = fields.Selection([('draft', 'Draft'), ('done', 'Done')])
    partner_id = fields.Many2one('res.partner')
    line_ids = fields.One2many('xc.line', 'item_id')


class XcLine(models.Model):
    _name = 'xc.line'
    _description = 'XML completion line'

    item_id = fields.Many2one('xc.item')
    qty = fields.Integer()
    item_state = fields.Selection(related='item_id.state')
