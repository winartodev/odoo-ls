from odoo import fields, models


class XpItem(models.Model):
    _name = 'xp.item'
    _description = 'XPath test item'

    name = fields.Char()
    partner_id = fields.Many2one('res.partner')
