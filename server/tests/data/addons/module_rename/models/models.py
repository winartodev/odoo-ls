from odoo import api, fields, models


class RenBase(models.Model):
    _name = 'ren.base'
    _description = 'Rename base'

    title = fields.Char()
    amount = fields.Float(compute='_compute_double')
    double = fields.Float(compute='_compute_double')
    other_id = fields.Many2one('ren.other')
    other_title = fields.Char(related='other_id.title')

    @api.depends('title')
    def _compute_double(self):
        for rec in self:
            rec.double = rec.amount * 2
            rec.title = rec.title or ''
        self.env['ren.other'].search([('title', '=', 'x')])


class RenChild(models.Model):
    _inherit = 'ren.base'

    extra = fields.Char()

    def use(self):
        return self.title


class RenOther(models.Model):
    _name = 'ren.other'
    _description = 'Rename other'

    title = fields.Char()
    base_id = fields.Many2one(comodel_name='ren.base')

    def use(self):
        return self.title
